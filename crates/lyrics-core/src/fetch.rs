//! Lookup order: local `.lrc` override, disk cache, LRCLIB.

use crate::{parse_lrc, Lyrics, NowPlaying};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;
use std::{fs, io};

pub const USER_AGENT: &str = "AchernarLyrics/0.1 (+https://achernar.club)";
const BASE: &str = "https://lrclib.net/api";
/// A search hit whose length differs more than this is probably another edit: don't sync it.
const MAX_DURATION_DIFF_S: f64 = 3.0;

type Error = Box<dyn std::error::Error + Send + Sync>;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Record {
    duration: Option<f64>,
    synced_lyrics: Option<String>,
    plain_lyrics: Option<String>,
}

impl From<Record> for Lyrics {
    fn from(r: Record) -> Self {
        Lyrics {
            synced: r.synced_lyrics.as_deref().map(parse_lrc).filter(|l| !l.is_empty()),
            plain: r.plain_lyrics.filter(|p| !p.is_empty()),
        }
    }
}

#[allow(deprecated)]
fn tls() -> ureq::tls::TlsConfig {
    ureq::tls::TlsConfig::builder()
        .unversioned_rustls_crypto_provider(Arc::new(rustls::crypto::ring::default_provider()))
        .build()
}

pub struct Fetcher {
    local_dir: PathBuf,
    cache_dir: PathBuf,
    agent: ureq::Agent,
}

impl Fetcher {
    pub fn new(local_dir: PathBuf, cache_dir: PathBuf) -> Self {
        let agent = ureq::Agent::config_builder()
            .timeout_global(Some(Duration::from_secs(10)))
            .user_agent(USER_AGENT)
            // ring, not the default aws-lc: it needs no C compiler.
            // rustls deprecates it for lacking post-quantum key exchange; fine for public lyrics.
            .tls_config(tls())
            .build()
            .into();
        Fetcher { local_dir, cache_dir, agent }
    }

    /// Blocking. `Ok(None)` means no lyrics exist; misses are not cached
    /// because LRCLIB may add the track later.
    pub fn fetch(&self, np: &NowPlaying) -> Result<Option<Lyrics>, Error> {
        let local = self.local_dir.join(format!("{}.lrc", safe_name(&format!("{} - {}", np.artist, np.title))));
        match fs::read_to_string(&local) {
            Ok(text) => return Ok(Some(Lyrics { synced: Some(parse_lrc(&text)), plain: None })),
            Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e.into()),
            Err(_) => {}
        }

        if let Some(id) = self.link(np) {
            // A dead link falls back to the normal lookup instead of hiding the song.
            if let Ok(r) = self.by_id(id) {
                return Ok(Some(r.into()));
            }
        }

        let key = np.id.clone().unwrap_or_else(|| {
            format!("{}|{}|{}", np.artist, np.title, np.duration_ms.unwrap_or(0) / 1000)
        });
        let cached = self.cache_dir.join(format!("{}.json", safe_name(&key)));
        // A corrupt cache entry is simply fetched again.
        if let Some(r) = fs::read(&cached).ok().and_then(|b| serde_json::from_slice::<Record>(&b).ok()) {
            return Ok(Some(r.into()));
        }

        let Some(record) = self.lookup(np)? else { return Ok(None) };
        // A failed cache write must not lose lyrics we already have.
        let _ = fs::create_dir_all(&self.cache_dir)
            .and_then(|_| fs::write(&cached, serde_json::to_vec(&record)?));
        Ok(Some(record.into()))
    }

    fn links_path(&self) -> PathBuf {
        self.cache_dir.join("links.json")
    }

    fn link(&self, np: &NowPlaying) -> Option<u64> {
        let links: HashMap<String, u64> = serde_json::from_slice(&fs::read(self.links_path()).ok()?).ok()?;
        links.get(&format!("{} - {}", np.artist, np.title)).copied()
    }

    /// Pins this song to one LRCLIB entry (`Some`) or goes back to the normal lookup (`None`).
    pub fn set_link(&self, np: &NowPlaying, id: Option<u64>) -> io::Result<()> {
        let mut links: HashMap<String, u64> =
            fs::read(self.links_path()).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
        let key = format!("{} - {}", np.artist, np.title);
        match id {
            Some(id) => links.insert(key, id),
            None => links.remove(&key),
        };
        fs::create_dir_all(&self.cache_dir)?;
        fs::write(self.links_path(), serde_json::to_vec(&links)?)
    }

    fn by_id(&self, id: u64) -> Result<Record, Error> {
        let mut res = self.agent.get(format!("{BASE}/get/{id}")).call()?;
        Ok(serde_json::from_str(&res.body_mut().read_to_string()?)?)
    }

    fn lookup(&self, np: &NowPlaying) -> Result<Option<Record>, Error> {
        // LRCLIB rejects a query without both.
        if np.title.is_empty() || np.artist.is_empty() {
            return Ok(None);
        }
        let duration_s = np.duration_ms.map(|ms| (ms + 500) / 1000);

        let mut get = self
            .agent
            .get(format!("{BASE}/get"))
            .query("track_name", &np.title)
            .query("artist_name", &np.artist);
        if let Some(album) = np.album.as_deref().filter(|a| !a.is_empty()) {
            get = get.query("album_name", album);
        }
        if let Some(d) = duration_s.filter(|d| (1..=3600).contains(d)) {
            get = get.query("duration", d.to_string());
        }
        match get.call() {
            Ok(mut res) => {
                let r: Record = serde_json::from_str(&res.body_mut().read_to_string()?)?;
                if r.synced_lyrics.is_some() {
                    return Ok(Some(r));
                }
                // Exact match has no timing: see if search has a synced one.
                let synced = self.search(np, duration_s).ok().flatten().filter(|s| s.synced_lyrics.is_some());
                Ok(synced.or(Some(r)))
            }
            Err(ureq::Error::StatusCode(404)) => self.search(np, duration_s),
            Err(e) => Err(e.into()),
        }
    }

    fn search(&self, np: &NowPlaying, duration_s: Option<u64>) -> Result<Option<Record>, Error> {
        let mut res = self
            .agent
            .get(format!("{BASE}/search"))
            .query("track_name", &np.title)
            .query("artist_name", &np.artist)
            .call()?;
        let records = serde_json::from_str(&res.body_mut().read_to_string()?)?;
        Ok(best_match(records, duration_s))
    }
}

/// The entry id from a lrclib.net link (`https://lrclib.net/tracks/123`) or a bare number.
pub fn parse_link(text: &str) -> Option<u64> {
    let text = text.trim();
    let digits = text.rsplit_once("/tracks/").map_or(text, |(_, id)| id);
    let digits = digits.split(['?', '#', '/']).next()?;
    digits.parse().ok()
}

/// Closest synced record of about the right length, else the first with plain lyrics.
fn best_match(records: Vec<Record>, duration_s: Option<u64>) -> Option<Record> {
    let diff = |r: &Record| match (r.duration, duration_s) {
        (Some(a), Some(b)) => (a - b as f64).abs(),
        _ => 0.0,
    };
    let synced = records
        .iter()
        .filter(|r| r.synced_lyrics.is_some() && diff(r) <= MAX_DURATION_DIFF_S)
        .min_by(|a, b| diff(a).total_cmp(&diff(b)));
    if let Some(r) = synced {
        return Some(r.clone());
    }
    let mut plain = records.into_iter().find(|r| r.plain_lyrics.is_some())?;
    plain.synced_lyrics = None;
    Some(plain)
}

/// Makes any track name usable as a file name on Windows.
fn safe_name(s: &str) -> String {
    let clean: String = s
        .chars()
        .map(|c| if c.is_control() || r#"<>:"/\|?*"#.contains(c) { '_' } else { c })
        .collect();
    // File names max out at 255 bytes; Thai is 3 bytes per char.
    if clean.len() <= 200 {
        return clean;
    }
    let mut end = 180;
    while !clean.is_char_boundary(end) {
        end -= 1;
    }
    let mut h = DefaultHasher::new();
    s.hash(&mut h);
    format!("{}-{:016x}", &clean[..end], h.finish())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn track(artist: &str, title: &str) -> NowPlaying {
        NowPlaying {
            id: None,
            title: title.into(),
            artist: artist.into(),
            album: None,
            duration_ms: Some(233_000),
            playing: true,
            position_ms: 0,
            observed_at_ms: 0,
        }
    }

    fn temp(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("lyrics-test-{}-{name}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn links_parse() {
        assert_eq!(parse_link("https://lrclib.net/tracks/4521?x=1"), Some(4521));
        assert_eq!(parse_link(" 77 "), Some(77));
        assert_eq!(parse_link("https://example.com/"), None);
    }

    #[test]
    fn file_names_are_safe() {
        assert_eq!(safe_name("AC/DC - Who?|1:2"), "AC_DC - Who__1_2");
        let long = safe_name(&"ก".repeat(200));
        assert!(long.len() <= 200);
        assert_ne!(long, safe_name(&"ก".repeat(201)));
    }

    #[test]
    fn local_file_wins_then_cache_is_used() {
        let (local, cache) = (temp("local"), temp("cache"));
        let f = Fetcher::new(local.clone(), cache.clone());
        let np = track("AC/DC", "เพลง");
        fs::write(cache.join("AC_DC_เพลง_233.json"), r#"{"syncedLyrics":"[00:01.00]cache"}"#).unwrap();
        assert_eq!(f.fetch(&np).unwrap().unwrap().synced.unwrap()[0].text, "cache");
        fs::write(local.join("AC_DC - เพลง.lrc"), "[00:01.00]local").unwrap();
        assert_eq!(f.fetch(&np).unwrap().unwrap().synced.unwrap()[0].text, "local");
        fs::remove_dir_all(local).unwrap();
        fs::remove_dir_all(cache).unwrap();
    }

    #[test]
    fn search_picks_closest_synced_and_never_syncs_a_wrong_length() {
        let records: Vec<Record> = serde_json::from_str(
            r#"[{"id":1,"duration":300,"syncedLyrics":"[00:01.00]long","plainLyrics":"p"},
                {"id":2,"duration":235,"syncedLyrics":"[00:01.00]near","plainLyrics":null},
                {"id":3,"duration":233,"syncedLyrics":"[00:01.00]exact","plainLyrics":null}]"#,
        )
        .unwrap();
        let best = best_match(records.clone(), Some(233)).unwrap();
        assert_eq!(best.synced_lyrics.as_deref(), Some("[00:01.00]exact"));
        let fallback = best_match(records, Some(100)).unwrap();
        assert_eq!(fallback.synced_lyrics, None);
        assert_eq!(fallback.plain_lyrics.as_deref(), Some("p"));
    }

    #[test]
    #[ignore = "hits lrclib.net"]
    fn live_lrclib() {
        let cache = temp("live");
        let f = Fetcher::new(cache.join("none"), cache.clone());
        let lyrics = f.fetch(&track("Borislav Slavov", "I Want to Live")).unwrap().unwrap();
        assert!(lyrics.synced.is_some() || lyrics.plain.is_some());
        fs::remove_dir_all(cache).unwrap();
    }
}
