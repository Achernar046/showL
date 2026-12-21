# Lyrics for Horizon

Synced lyrics inside [Horizon](https://playhorizon.dev) (Minecraft Java rewritten in Rust). Windows 10/11 and the Horizon launcher only.

Music comes from any player that shows up in Windows media controls (Spotify free works). Lyrics come from [LRCLIB](https://lrclib.net); no Spotify Web API, no account.

## Parts
- `crates/lyrics-core` – LRC parser, sync, LRCLIB client, disk cache
- `crates/lyrics-desktop` – Windows media source and helper (`--feed` for the mod, an overlay window otherwise)
- `horizon-mod` – native Horizon mod: widget, HUD and in-world lyrics

## Build and install
```
cargo test
cargo build --release -p lyrics-desktop
python scripts/package.py
```
`package.py` writes `achernar_lyrics.hmod` and copies the helper to `%APPDATA%\achernar\AchernarLyrics\`.

Then copy the `.hmod` to `%APPDATA%\horizon\horizon-native-mods\`, add `mod.achernar_lyrics:true` to `horizon-mods.txt`, and run
`horizon-launcher native-build --instance <name>` (the launcher asks you to allow native code for the mod).

## Use
Play a song, start the game, then Options → Mods → Achernar Lyrics (HUD, world or both, widget, colours, animations).
Chat: `/lyrics offset +100|-100|reset`, `/lyrics link <lrclib.net link>`, `/lyrics forget`.
Your own lyrics: `<artist> - <title>.lrc` in `%APPDATA%\achernar\AchernarLyrics\data\lyrics`.

See `CLAUDE.md` for details and what was tested in game.
