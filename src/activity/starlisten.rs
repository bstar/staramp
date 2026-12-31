//! Verify write access without creating a listen or changing presence.
//! Keep the verified origin, account and device together with the token.
use anyhow::{ensure, Result};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

#[derive(Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Credentials {
    server: String,
    token: String,
    owner_id: String,
    device_id: String,
}

#[derive(Deserialize)]
struct Identity {
    owner_id: String,
    device_id: String,
}

fn valid_id(value: &str) -> bool {
    Uuid::parse_str(value).is_ok_and(|id| !id.is_nil())
}

fn valid_token(token: &str) -> bool {
    token.len() == 64 && token.bytes().all(|b| b.is_ascii_hexdigit())
}

pub fn origin(input: &str) -> Result<String> {
    let input = input.trim();
    let url =
        url::Url::parse(input).map_err(|_| anyhow::anyhow!("enter an HTTPS server address"))?;
    ensure!(
        input.starts_with("https://")
            && url.scheme() == "https"
            && url.host().is_some()
            && url.username().is_empty()
            && url.password().is_none()
            && url.path() == "/"
            && url.query().is_none()
            && url.fragment().is_none(),
        "enter only the HTTPS server and optional port"
    );
    Ok(url.origin().ascii_serialization())
}

impl Credentials {
    pub(super) fn configured(&self) -> bool {
        valid_token(&self.token)
            && valid_id(&self.owner_id)
            && valid_id(&self.device_id)
            && origin(&self.server).is_ok()
    }

    pub fn check(server: &str, token: &str) -> Result<Self> {
        let server = origin(server)?;
        let token = token.trim();
        ensure!(
            valid_token(token),
            "expected a 64-digit hexadecimal device token"
        );
        Self::request(&agent(), server, token)
    }

    fn request(agent: &ureq::Agent, server: String, token: &str) -> Result<Self> {
        let mut response = agent
            .post(format!("{server}/v1/auth/check"))
            .header("Authorization", format!("Bearer {token}"))
            .send_empty()
            .map_err(|_| anyhow::anyhow!("could not reach the HTTPS server"))?;
        match response.status().as_u16() {
            200 => (),
            401 => anyhow::bail!("invalid or revoked device token"),
            403 => anyhow::bail!("device token lacks write access"),
            code => anyhow::bail!("write access check failed (HTTP {code})"),
        }
        let identity: Identity = response
            .body_mut()
            .with_config()
            .limit(4096)
            .read_json()
            .map_err(|_| anyhow::anyhow!("invalid device response"))?;
        ensure!(
            valid_id(&identity.owner_id) && valid_id(&identity.device_id),
            "invalid device identity"
        );
        Ok(Self {
            server,
            token: token.into(),
            owner_id: identity.owner_id,
            device_id: identity.device_id,
        })
    }

    pub fn save(self) -> Result<()> {
        let mut credentials = super::Credentials::load()?;
        credentials.starlisten = self;
        credentials.save()
    }
}

fn agent() -> ureq::Agent {
    starcore::net::builder(concat!("staramp/", env!("CARGO_PKG_VERSION")))
        .https_only(true)
        .max_redirects(0)
        .build()
        .into()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead, BufReader, Write};

    #[test]
    fn accepts_only_a_server_origin_and_never_redirects_credentials() {
        assert!(agent().config().https_only());
        assert_eq!(agent().config().max_redirects(), 0);
        for invalid in [
            "http://example.invalid",
            "https://user@example.invalid",
            "https://example.invalid/api",
            "https://example.invalid?token=x",
            "https://example.invalid/#x",
        ] {
            assert!(origin(invalid).is_err());
        }
        assert_eq!(
            origin("https://example.invalid:8443/").unwrap(),
            "https://example.invalid:8443"
        );
        assert!(Credentials::check("https://example.invalid", "invalid").is_err());
    }

    #[test]
    fn checks_write_access_before_saving_a_device() {
        // Only this loopback fixture uses HTTP. Production requires verified TLS.
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let server = format!("http://{}", listener.local_addr().unwrap());
        let worker = std::thread::spawn(move || {
            for status in [200, 401, 403] {
                let (mut socket, _) = listener.accept().unwrap();
                let headers: Vec<_> = BufReader::new(&socket)
                    .lines()
                    .map(|line| line.unwrap().to_ascii_lowercase())
                    .take_while(|s| !s.is_empty())
                    .collect();
                assert_eq!(headers[0], "post /v1/auth/check http/1.1");
                assert_eq!(
                    headers
                        .iter()
                        .filter(|h| h.starts_with("authorization:"))
                        .count(),
                    1
                );
                assert!(headers.contains(&format!("authorization: bearer {}", "a".repeat(64))));
                let body = serde_json::json!({"owner_id":Uuid::new_v4().to_string(), "device_id":Uuid::new_v4().to_string()}).to_string();
                write!(socket,"HTTP/1.1 {status} Test\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",body.len()).unwrap();
            }
        });
        let local: ureq::Agent = ureq::Agent::config_builder()
            .proxy(None)
            .http_status_as_error(false)
            .build()
            .into();
        let check = || Credentials::request(&local, server.clone(), &"a".repeat(64));
        let device = check().unwrap();
        assert!(valid_id(&device.device_id) && valid_id(&device.owner_id));
        assert!(check().is_err());
        assert!(check().is_err());
        worker.join().unwrap();
    }
}
