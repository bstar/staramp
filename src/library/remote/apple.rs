//! Album artwork only. Never request previews or audio.
use super::*;
use std::io::Read;

#[derive(Default)]
pub(super) struct Apple {
    last_search: Option<Instant>,
    quiet_until: Option<Instant>,
    failures: u32,
}

fn title(album: &str) -> &str {
    let lower = album.to_ascii_lowercase();
    [" [disc ", " (disc ", " [cd ", " (cd "]
        .iter()
        .filter_map(|s| lower.find(s))
        .min()
        .map_or(album, |i| &album[..i])
}

fn words(s: &str) -> Vec<String> {
    s.split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .map(str::to_lowercase)
        .collect()
}

fn artwork(body: &[u8], artist: &str, album: &str) -> Result<Option<String>, ()> {
    let json: serde_json::Value = serde_json::from_slice(body).map_err(|_| ())?;
    let rows = json["results"].as_array().ok_or(())?;
    let mut matched = false;
    for row in rows {
        let Some(name) = row["collectionName"].as_str() else {
            continue;
        };
        if !row["artistName"]
            .as_str()
            .is_some_and(|a| words(a) == words(artist))
            || words(name) != words(title(album))
            || words(name).is_empty()
        {
            continue;
        }
        matched = true;
        let Some(url) = row["artworkUrl100"]
            .as_str()
            .and_then(|u| url::Url::parse(u).ok())
        else {
            continue;
        };
        if url.scheme() == "https"
            && url.host_str().is_some_and(|h| h.ends_with(".mzstatic.com"))
            && url.port().is_none()
            && url.path().ends_with("/100x100bb.jpg")
        {
            return Ok(Some(
                url.as_str().replace("/100x100bb.jpg", "/600x600bb.jpg"),
            ));
        }
    }
    if matched {
        Err(())
    } else {
        Ok(None)
    }
}

impl Apple {
    pub(super) fn lookup(
        &mut self,
        agent: &ureq::Agent,
        artist: &str,
        album: &str,
        hit: &Path,
    ) -> Result<Option<PathBuf>, ()> {
        self.lookup_with(artist, album, hit, |url| {
            let response = agent.get(url).call().map_err(|_| ())?;
            let status = response.status().as_u16();
            if status != 200 {
                return Ok((status, Vec::new()));
            }
            let mut bytes = Vec::new();
            response
                .into_body()
                .into_reader()
                .take(8 * 1024 * 1024 + 1)
                .read_to_end(&mut bytes)
                .map_err(|_| ())?;
            if bytes.len() > 8 * 1024 * 1024 {
                return Err(());
            }
            Ok((status, bytes))
        })
    }

    fn lookup_with(
        &mut self,
        artist: &str,
        album: &str,
        hit: &Path,
        mut send: impl FnMut(&str) -> Result<(u16, Vec<u8>), ()>,
    ) -> Result<Option<PathBuf>, ()> {
        if self.quiet_until.is_some_and(|t| Instant::now() < t) {
            return Err(());
        }
        let url = format!(
            "https://itunes.apple.com/search?term={}&entity=album&limit=10",
            urlencode(&format!("{} {}", artist, title(album)))
        );
        let mut get = |url: &str, search: bool| {
            for attempt in 0..2 {
                if search {
                    if let Some(last) = self.last_search {
                        std::thread::sleep(Duration::from_secs(3).saturating_sub(last.elapsed()));
                    }
                    self.last_search = Some(Instant::now());
                }
                match send(url) {
                    Ok((200, bytes)) => return Ok(bytes),
                    Ok((500..=599, _)) | Err(()) if attempt == 0 => {
                        std::thread::sleep(Duration::from_secs(1))
                    }
                    _ => return Err(()),
                }
            }
            Err(())
        };
        let result = (|| {
            let Some(image) = artwork(&get(&url, true)?, artist, album)? else {
                return Ok(None);
            };
            let bytes = get(&image, false)?;
            if !bytes.starts_with(&[0xff, 0xd8])
                || crate::util::image::decode_limited(&bytes, crate::util::image::MAX_DIMENSION)
                    .is_err()
            {
                return Err(());
            }
            starcore::fs::write_atomic(hit, &bytes).map_err(|_| ())?;
            tracing::info!("cached Apple album artwork");
            Ok(Some(hit.to_path_buf()))
        })();
        if result.is_err() {
            self.quiet_until = Some(
                Instant::now() + (BACKOFF_START * (1 << self.failures.min(6))).min(BACKOFF_MAX),
            );
            self.failures += 1;
            tracing::warn!("Apple artwork lookup failed, backing off");
        } else {
            *self = Self {
                last_search: self.last_search,
                ..Self::default()
            }
        }
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    const ALBUM: &str = "Against The Odds 1974-1982 [Disc 2 - Blondie]";
    const BODY: &str = r#"{"results":[{"artistName":"Blondie","collectionName":"Against The Odds: 1974 - 1982","artworkUrl100":"https://is1-ssl.mzstatic.com/image/thumb/100x100bb.jpg"}]}"#;

    #[test]
    fn box_set_requires_artist_title_and_trusted_image_host() {
        assert!(artwork(BODY.as_bytes(), "Blondie", ALBUM)
            .unwrap()
            .unwrap()
            .ends_with("/600x600bb.jpg"));
        assert_eq!(artwork(BODY.as_bytes(), "Other", ALBUM), Ok(None));
        assert_eq!(
            artwork(BODY.as_bytes(), "Blondie", "Against The Odds Live"),
            Ok(None)
        );
        assert!(artwork(
            BODY.replace("mzstatic.com", "example.org").as_bytes(),
            "Blondie",
            ALBUM
        )
        .is_err());
    }

    #[test]
    fn retries_transient_image_errors_and_publishes_only_decodable_art() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("cover.jpg");
        let mut bytes = std::io::Cursor::new(Vec::new());
        starcore::image::DynamicImage::new_rgb8(8, 8)
            .write_to(&mut bytes, starcore::image::ImageFormat::Jpeg)
            .unwrap();
        let mut attempts = 0;
        let result = Apple::default().lookup_with("Blondie", ALBUM, &path, |url| {
            if url.starts_with("https://itunes.apple.com/") {
                assert!(!url.contains("Disc"));
                return Ok((200, BODY.as_bytes().to_vec()));
            }
            attempts += 1;
            if attempts == 1 {
                return Ok((503, vec![]));
            }
            Ok((200, bytes.get_ref().clone()))
        });
        assert_eq!(result, Ok(Some(path.clone())));
        assert_eq!(std::fs::read(path).unwrap(), bytes.into_inner());
    }

    #[test]
    fn invalid_images_are_not_cached_and_backoff_is_independent() {
        let dir = tempfile::tempdir().unwrap();
        let mut f = Fetcher::new(dir.path()).unwrap();
        let hit = dir.path().join("bad.jpg");
        assert!(f
            .apple
            .lookup_with("Blondie", ALBUM, &hit, |url| {
                Ok((
                    200,
                    if url.contains("itunes.apple.com") {
                        BODY.as_bytes().to_vec()
                    } else {
                        vec![0xff, 0xd8]
                    },
                ))
            })
            .is_err());
        assert!(!hit.exists());
        assert!(f.quiet_until.is_none());
        assert!(f
            .apple
            .lookup_with("Blondie", ALBUM, &hit, |_| panic!("still backing off"))
            .is_err());
    }

    #[test]
    #[ignore = "contacts Apple's live artwork catalog"]
    fn live_box_set_during_primary_outage() {
        let dir = tempfile::tempdir().unwrap();
        let mut f = Fetcher::new(dir.path()).unwrap();
        f.quiet_until = Some(Instant::now() + Duration::from_secs(60));
        let detail = AlbumDetail {
            album: Some(ALBUM.into()),
            artist: Some("Blondie".into()),
            year: Some(2022),
            original_year: None,
            codec: None,
            genre: None,
            mb_release_id: None,
            mb_artist_id: None,
            track_count: 19,
            total_ms: 0,
            dir_id: 1,
            file_rel: "disc2.mp3".into(),
            track_title: None,
            track_artist: None,
        };
        let cached = f.cover(&detail).unwrap().unwrap();
        assert!(cached.is_file());
        f.apple.quiet_until = f.quiet_until;
        assert_eq!(f.cover(&detail), Ok(Some(cached)));
    }
}
