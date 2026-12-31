import Foundation
import Security

public enum MediaError: Error {
    case invalidHost, unavailable, invalidResponse, unpaired, keychain
    case rejected(Int)
}

// A separate, non-synchronizing Keychain item for each verified HTTPS origin.
struct CredentialStore {
    let origin: String

    private var query: [String: Any] {
        [
            kSecClass as String: kSecClassGenericPassword,
            kSecAttrService as String: "staramp.media.v1",
            kSecAttrAccount as String: origin,
            kSecAttrSynchronizable as String: false
        ]
    }

    func save(_ value: String) throws {
        let attributes: [String: Any] = [
            kSecValueData as String: Data(value.utf8),
            kSecAttrAccessible as String: kSecAttrAccessibleAfterFirstUnlockThisDeviceOnly
        ]
        let status = SecItemUpdate(query as CFDictionary, attributes as CFDictionary)
        if status == errSecItemNotFound {
            let item = query.merging(attributes) { _, new in new }
            guard SecItemAdd(item as CFDictionary, nil) == errSecSuccess else {
                throw MediaError.keychain
            }
        } else if status != errSecSuccess {
            throw MediaError.keychain
        }
    }

    func read() throws -> String {
        var request = query
        request[kSecReturnData as String] = true
        var item: CFTypeRef?
        let status = SecItemCopyMatching(request as CFDictionary, &item)
        if status == errSecItemNotFound { throw MediaError.unpaired }
        guard status == errSecSuccess, let bytes = item as? Data,
              let value = String(data: bytes, encoding: .utf8) else {
            throw MediaError.keychain
        }
        return value
    }

    func forget() throws {
        let status = SecItemDelete(query as CFDictionary)
        guard status == errSecSuccess || status == errSecItemNotFound else {
            throw MediaError.keychain
        }
    }
}

private final class NoRedirect: NSObject, URLSessionTaskDelegate {
    func urlSession(
        _ session: URLSession, task: URLSessionTask,
        willPerformHTTPRedirection response: HTTPURLResponse,
        newRequest request: URLRequest,
        completionHandler: @escaping @Sendable (URLRequest?) -> Void
    ) {
        completionHandler(nil)
    }
}

public actor MediaHost {
    public struct Device: Decodable, Sendable {
        public let device_id: UUID
        public let permissions: [String]
    }

    private struct Enrollment: Decodable {
        let credential: String
    }

    private let base: URL
    private let store: CredentialStore
    private let session: URLSession

    public init(origin: URL) throws {
        guard var parts = URLComponents(url: origin, resolvingAgainstBaseURL: true),
              parts.scheme?.lowercased() == "https", let host = parts.host, !host.isEmpty,
              parts.user == nil, parts.password == nil, parts.query == nil,
              parts.fragment == nil, ["", "/"].contains(parts.path) else {
            throw MediaError.invalidHost
        }
        parts.scheme = "https"
        parts.host = host.lowercased()
        if parts.port == 443 { parts.port = nil }
        parts.path = ""
        guard let url = parts.url else { throw MediaError.invalidHost }
        base = url
        store = CredentialStore(origin: url.absoluteString)
        let config = URLSessionConfiguration.ephemeral
        config.urlCache = nil
        config.httpCookieStorage = nil
        config.urlCredentialStorage = nil
        session = URLSession(configuration: config, delegate: NoRedirect(), delegateQueue: nil)
    }

    deinit { session.invalidateAndCancel() }

    public func pair(code: String) async throws -> Device {
        var request = URLRequest(url: base.appending(path: "v1/pair"))
        request.httpMethod = "POST"
        request.setValue("application/json", forHTTPHeaderField: "Content-Type")
        request.httpBody = try JSONEncoder().encode(["code": code.trimmingCharacters(in: .whitespacesAndNewlines)])
        return try accept(await send(request))
    }

    private func accept(_ data: Data) throws -> Device {
        let decoder = JSONDecoder()
        guard let device = try? decoder.decode(Device.self, from: data),
              let enrollment = try? decoder.decode(Enrollment.self, from: data),
              enrollment.credential.wholeMatch(of: /amp1\.[0-9a-f]{64}/) != nil else {
            throw MediaError.invalidResponse
        }
        try store.save(enrollment.credential)
        return device
    }

    /// Fetch the device inventory using only this origin's Keychain item.
    public func devices() async throws -> Data {
        var request = URLRequest(url: base.appending(path: "v1/devices"))
        request.setValue("Bearer " + (try store.read()), forHTTPHeaderField: "Authorization")
        return try await send(request)
    }

    public func forget() throws { try store.forget() }

    private func send(_ request: URLRequest) async throws -> Data {
        let result: (Data, URLResponse)
        do {
            result = try await session.data(for: request)
        } catch {
            throw MediaError.unavailable
        }
        guard let response = result.1 as? HTTPURLResponse else { throw MediaError.invalidResponse }
        guard response.statusCode == 200 else { throw MediaError.rejected(response.statusCode) }
        return result.0
    }
}
