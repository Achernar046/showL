//! Now-playing from Windows GSMTC (Spotify desktop, browsers, most players).

use lyrics_core::NowPlaying;
use std::time::{SystemTime, UNIX_EPOCH};
use windows::Media::Control::{
    GlobalSystemMediaTransportControlsSession as Session,
    GlobalSystemMediaTransportControlsSessionManager as Manager,
    GlobalSystemMediaTransportControlsSessionPlaybackStatus as Status,
};

/// 100 ns ticks between 1601-01-01 (Windows epoch) and 1970-01-01.
const EPOCH_DIFF_TICKS: i64 = 116_444_736_000_000_000;

/// Clock shared with `NowPlaying::observed_at_ms`.
pub fn now_ms() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64)
}

fn ticks_to_ms(ticks: i64) -> u64 {
    ticks.max(0) as u64 / 10_000
}

fn is_playing(session: &Session) -> windows::core::Result<bool> {
    Ok(session.GetPlaybackInfo()?.PlaybackStatus()? == Status::Playing)
}

fn score(session: &Session) -> u8 {
    let spotify = session
        .SourceAppUserModelId()
        .is_ok_and(|id| id.to_string_lossy().to_lowercase().contains("spotify"));
    u8::from(is_playing(session).unwrap_or(false)) * 2 + u8::from(spotify)
}

pub struct Source(Manager);

impl Source {
    pub fn new() -> windows::core::Result<Self> {
        Ok(Source(Manager::RequestAsync()?.join()?))
    }

    /// A playing session beats a paused one and Spotify beats other apps; otherwise
    /// whatever Windows calls current (which may be an idle game launcher).
    fn pick(&self) -> windows::core::Result<Option<Session>> {
        let best = self
            .0
            .GetSessions()?
            .into_iter()
            .map(|s| (score(&s), s))
            .filter(|(score, _)| *score > 0)
            .max_by_key(|(score, _)| *score);
        if let Some((_, s)) = best {
            return Ok(Some(s));
        }
        // GetCurrentSession reports "no session" as an error carrying a success code.
        match self.0.GetCurrentSession() {
            Ok(s) => Ok(Some(s)),
            Err(e) if e.code().is_ok() => Ok(None),
            Err(e) => Err(e),
        }
    }

    /// The cover art of the chosen session as the player gave it (PNG or JPEG bytes).
    pub fn cover(&self) -> Option<Vec<u8>> {
        use windows::Storage::Streams::DataReader;
        let session = self.pick().ok()??;
        let props = session.TryGetMediaPropertiesAsync().ok()?.join().ok()?;
        let stream = props.Thumbnail().ok()?.OpenReadAsync().ok()?.join().ok()?;
        let size = u32::try_from(stream.Size().ok()?).ok().filter(|s| (1..=8_000_000).contains(s))?;
        let reader = DataReader::CreateDataReader(&stream.GetInputStreamAt(0).ok()?).ok()?;
        reader.LoadAsync(size).ok()?.join().ok()?;
        let mut bytes = vec![0u8; size as usize];
        reader.ReadBytes(&mut bytes).ok()?;
        Some(bytes)
    }

    /// The chosen media session and its app id; `None` when nothing is registered.
    pub fn read(&self) -> windows::core::Result<Option<(String, NowPlaying)>> {
        let Some(session) = self.pick()? else { return Ok(None) };
        let app = session.SourceAppUserModelId()?.to_string_lossy();
        let props = session.TryGetMediaPropertiesAsync()?.join()?;
        let timeline = session.GetTimelineProperties()?;
        let playing = is_playing(&session)?;

        let album = props.AlbumTitle()?.to_string_lossy();
        let end = ticks_to_ms(timeline.EndTime()?.duration);
        // Position is as of LastUpdatedTime; players that never set it get "now".
        let updated = timeline.LastUpdatedTime()?.universal_time;
        let observed_at_ms = if updated > EPOCH_DIFF_TICKS {
            ticks_to_ms(updated - EPOCH_DIFF_TICKS)
        } else {
            now_ms()
        };

        Ok(Some((
            app,
            NowPlaying {
                id: None,
                title: props.Title()?.to_string_lossy(),
                artist: props.Artist()?.to_string_lossy(),
                album: (!album.is_empty()).then_some(album),
                duration_ms: (end > 0).then_some(end),
                playing,
                position_ms: ticks_to_ms(timeline.Position()?.duration),
                observed_at_ms,
            },
        )))
    }
}
