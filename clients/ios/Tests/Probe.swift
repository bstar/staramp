// Run as an entitled app. A hostless package test runner lacks a Keychain group.
import Foundation
import Security
import SwiftUI

@main
struct Probe: App {
    var body: some Scene {
        WindowGroup {
            Text("Media pairing check").task {
                let status: String
                do {
                    try await Self.exercise()
                    status = "MediaPairing passed"
                } catch {
                    if let failure = error as? MediaError {
                        status = "MediaPairing failed \(failure)"
                    } else {
                        status = "MediaPairing failed"
                    }
                }
                try? status.write(to: URL.documentsDirectory.appending(path: "result"),
                                  atomically: true, encoding: .utf8)
            }
        }
    }

    static func exercise() async throws {
        for address in ["http://host.invalid", "https://host.invalid/code", "https://host.invalid?x=1",
                        "https://user@host.invalid", "https://host.invalid/#abc"] {
            do {
                _ = try MediaHost(origin: URL(string: address)!)
                throw MediaError.invalidResponse
            } catch MediaError.invalidHost {}
        }

        guard let port = ProcessInfo.processInfo.environment["TEST_PORT"] else {
            throw MediaError.invalidHost
        }
        let origin = "https://127.0.0.1:" + port
        let host = try MediaHost(origin: URL(string: origin + "/")!)
        let store = CredentialStore(origin: origin)
        defer { try? store.forget() }
        for _ in 0..<2 {
            let paired = try await host.pair(code: "fixture\n")
            guard paired.permissions == ["playback"] else { throw MediaError.invalidResponse }
            let fresh = try MediaHost(origin: URL(string: origin)!)
            _ = try await fresh.devices()
        }
        do {
            _ = try await host.pair(code: "redirect")
            throw MediaError.invalidResponse
        } catch MediaError.rejected(307) {}
        do {
            _ = try CredentialStore(origin: "https://127.0.0.1").read()
            throw MediaError.invalidResponse
        } catch MediaError.unpaired {}

        let query: [String: Any] = [
            kSecClass as String: kSecClassGenericPassword,
            kSecAttrService as String: "staramp.media.v1",
            kSecAttrAccount as String: origin,
            kSecReturnAttributes as String: true
        ]
        var result: CFTypeRef?
        guard SecItemCopyMatching(query as CFDictionary, &result) == errSecSuccess,
              let attrs = result as? [String: Any],
              attrs[kSecAttrAccessible as String] as? String == kSecAttrAccessibleAfterFirstUnlockThisDeviceOnly as String
        else { throw MediaError.keychain }
        try await host.forget()
        do {
            _ = try store.read()
            throw MediaError.invalidResponse
        } catch MediaError.unpaired {}
    }
}
