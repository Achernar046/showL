//! Core of the lyrics helper: types, LRC parser, sync, lyrics lookup.

mod config;
mod fetch;
pub use config::Config;
pub use fetch::{parse_link, Fetcher, USER_AGENT};

/// Times are plain milliseconds (not `Instant`). The caller must use the same clock for `observed_at_ms` and `now_ms`.
#[derive(Debug, Clone, PartialEq)]
pub struct NowPlaying {
    pub id: Option<String>,
    pub title: String,
    pub artist: String,
    pub album: Option<String>,
    pub duration_ms: Option<u64>,
    pub playing: bool,
    pub position_ms: u64,
    pub observed_at_ms: u64,
}

#[derive(Debug, Clone, PartialEq)]
pub struct LrcLine {
    pub t_ms: u64,
    pub text: String,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Lyrics {
    pub synced: Option<Vec<LrcLine>>,
    pub plain: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct View {
    pub prev: Option<String>,
    pub current: Option<String>,
    pub next: Option<String>,
    /// 0.0..=1.0 through the current line.
    pub progress: f32,
}

/// Parses LRC. Empty lines are kept as gaps; output is sorted by time.
/// `[offset:+N]` makes lyrics appear N ms sooner (the usual LRC convention).
pub fn parse_lrc(src: &str) -> Vec<LrcLine> {
    let mut lines = Vec::new();
    let mut offset: i64 = 0;
    for raw in src.trim_start_matches('\u{feff}').lines() {
        let mut rest = raw.trim();
        let mut times = Vec::new();
        while let Some((tag, after)) = rest.strip_prefix('[').and_then(|r| r.split_once(']')) {
            if let Some(t) = parse_time(tag) {
                times.push(t);
                rest = after.trim_start();
            } else {
                if let Some(v) = tag.strip_prefix("offset:") {
                    offset = v.trim().parse().unwrap_or(0);
                }
                break;
            }
        }
        lines.extend(times.into_iter().map(|t_ms| LrcLine { t_ms, text: rest.to_string() }));
    }
    for line in &mut lines {
        line.t_ms = line.t_ms.saturating_add_signed(offset.saturating_neg());
    }
    lines.sort_by_key(|l| l.t_ms);
    lines
}

/// `mm:ss`, `mm:ss.x`, `mm:ss.xx` or `mm:ss.xxx`.
fn parse_time(tag: &str) -> Option<u64> {
    fn num(s: &str) -> Option<u64> {
        (!s.is_empty() && s.len() <= 6 && s.bytes().all(|b| b.is_ascii_digit()))
            .then(|| s.parse().ok())?
    }
    let (min, sec) = tag.split_once(':')?;
    let (sec, frac) = sec.split_once('.').unwrap_or((sec, "0"));
    if frac.len() > 3 {
        return None;
    }
    let frac_ms = num(frac)? * 10u64.pow(3 - frac.len() as u32);
    Some(num(min)? * 60_000 + num(sec)? * 1000 + frac_ms)
}

pub fn estimate_position(np: &NowPlaying, now_ms: u64, offset_ms: i64) -> u64 {
    let elapsed = if np.playing { now_ms.saturating_sub(np.observed_at_ms) } else { 0 };
    let pos = np.position_ms.saturating_add(elapsed).saturating_add_signed(offset_ms);
    np.duration_ms.map_or(pos, |d| pos.min(d))
}

/// Index of the line being sung, `None` before the first. Re-render when this changes.
pub fn line_index(lines: &[LrcLine], pos_ms: u64) -> Option<usize> {
    lines.partition_point(|l| l.t_ms <= pos_ms).checked_sub(1)
}

pub fn view_at(lyrics: &Lyrics, pos_ms: u64) -> View {
    let Some(lines) = lyrics.synced.as_deref() else { return View::default() };
    let current = line_index(lines, pos_ms);
    let next = current.map_or(0, |i| i + 1);
    let text = |i: usize| lines.get(i).map(|l| l.text.clone());
    let progress = match (current.and_then(|i| lines.get(i)), lines.get(next)) {
        (Some(c), Some(n)) if n.t_ms > c.t_ms => (pos_ms - c.t_ms) as f32 / (n.t_ms - c.t_ms) as f32,
        _ => 0.0,
    };
    View {
        prev: current.and_then(|i| i.checked_sub(1)).and_then(text),
        current: current.and_then(text),
        next: text(next),
        progress,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn line(t_ms: u64, text: &str) -> LrcLine {
        LrcLine { t_ms, text: text.into() }
    }

    #[test]
    fn parses_thai_bom_crlf_multi_timestamp_and_gaps() {
        let src = "\u{feff}[ar:ศิลปิน]\r\n[ti:เพลง]\r\n[00:20.00][01:00.5]ท่อนฮุก\r\n[00:01.25]สวัสดีครับ\r\n[00:30.123]\r\n[00:40][Chorus]\r\nไม่มีเวลา\r\n";
        assert_eq!(
            parse_lrc(src),
            vec![
                line(1_250, "สวัสดีครับ"),
                line(20_000, "ท่อนฮุก"),
                line(30_123, ""),
                line(40_000, "[Chorus]"),
                line(60_500, "ท่อนฮุก"),
            ]
        );
    }

    #[test]
    fn positive_offset_shows_lyrics_sooner() {
        assert_eq!(parse_lrc("[offset:+500]\n[00:02.00]a"), vec![line(1_500, "a")]);
        assert_eq!(parse_lrc("[00:02.00]a\n[offset:-500]"), vec![line(2_500, "a")]);
        assert_eq!(parse_lrc("[offset:5000]\n[00:02.00]a"), vec![line(0, "a")]);
    }

    #[test]
    fn rejects_malformed_timestamps() {
        assert!(parse_lrc("[aa:bb]x\n[00:01.1234]x\n[00:]x\n[+1:02]x\n[00:01.00").is_empty());
    }

    #[test]
    fn position_interpolates_only_while_playing() {
        let mut np = NowPlaying {
            id: None,
            title: String::new(),
            artist: String::new(),
            album: None,
            duration_ms: Some(10_000),
            playing: true,
            position_ms: 1_000,
            observed_at_ms: 500,
        };
        assert_eq!(estimate_position(&np, 2_500, 100), 3_100);
        assert_eq!(estimate_position(&np, 2_500, -9_000), 0);
        assert_eq!(estimate_position(&np, 99_000, 0), 10_000);
        np.playing = false;
        assert_eq!(estimate_position(&np, 2_500, 100), 1_100);
    }

    #[test]
    fn view_around_current_line() {
        let lyrics = Lyrics {
            synced: Some(vec![line(1_000, "a"), line(2_000, "b"), line(4_000, "c")]),
            plain: None,
        };
        let s = |v: &str| Some(v.to_string());
        assert_eq!(view_at(&lyrics, 0), View { next: s("a"), ..View::default() });
        assert_eq!(
            view_at(&lyrics, 3_000),
            View { prev: s("a"), current: s("b"), next: s("c"), progress: 0.5 }
        );
        assert_eq!(view_at(&lyrics, 9_000), View { prev: s("b"), current: s("c"), next: None, progress: 0.0 });
        assert_eq!(view_at(&Lyrics::default(), 0), View::default());
    }
}
