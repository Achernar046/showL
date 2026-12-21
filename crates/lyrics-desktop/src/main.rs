//! Lyrics overlay window. `--feed` prints the lyric lines for the Horizon mod instead,
//! `--probe` prints what the OS says is playing.

mod overlay;
mod source;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    if std::env::args().any(|a| a == "--probe") {
        probe()?;
    } else if std::env::args().any(|a| a == "--feed") {
        overlay::feed()?;
    } else {
        overlay::run()?;
    }
    Ok(())
}

fn probe() -> windows::core::Result<()> {
    use lyrics_core::estimate_position;
    use source::{now_ms, Source};

    let clock = |ms: u64| format!("{}:{:02}.{}", ms / 60_000, ms / 1000 % 60, ms % 1000 / 100);
    let src = Source::new()?;
    loop {
        match src.read() {
            Ok(Some((app, np))) => {
                let now = now_ms();
                println!(
                    "{} {} - {} | est {} / {} | raw {} ({} ms old) | {app}",
                    if np.playing { ">" } else { "||" },
                    np.artist,
                    np.title,
                    clock(estimate_position(&np, now, 0)),
                    np.duration_ms.map_or("?".into(), clock),
                    clock(np.position_ms),
                    now.saturating_sub(np.observed_at_ms),
                );
            }
            Ok(None) => println!("no media session (start playing something)"),
            // Sessions can vanish mid-read when a player closes; keep going.
            Err(e) => eprintln!("read failed: {e}"),
        }
        std::thread::sleep(std::time::Duration::from_secs(1));
    }
}
