# Lyrics for Horizon

Synced lyrics inside [Horizon](https://playhorizon.dev) (Minecraft Java rewritten in Rust). Windows 10/11 and the Horizon launcher only.

Music comes from any player that shows up in Windows media controls (Spotify free works). Lyrics come from [LRCLIB](https://lrclib.net); no Spotify Web API, no account.

## Parts
- `crates/lyrics-core` – LRC parser, sync, LRCLIB client, disk cache
- `crates/lyrics-desktop` – Windows media source and helper (`--feed` for the mod, an overlay window otherwise)
- `horizon-mod` – native Horizon mod: widget, HUD and in-world lyrics

## Install
Easiest: download `achernar_lyrics.hmod` and `lyrics-desktop.exe` from the [latest release](https://github.com/Achernar046/showL/releases/latest).

1. Put `lyrics-desktop.exe` in `%APPDATA%\achernar\AchernarLyrics\`.
2. Put `achernar_lyrics.hmod` in `%APPDATA%\horizon\horizon-native-mods\`.
3. Add the line `mod.achernar_lyrics:true` to `horizon-mods.txt` of the instance (for the main instance: `%APPDATA%\horizon\horizon-mods.txt`).
4. Build the mod into the instance: `horizon-launcher native-build --instance <name>`. The launcher asks you to allow native code for the mod; this runs code with your rights, so read the source first if you want.

Or build from source:
```
cargo test
cargo build --release -p lyrics-desktop
python scripts/package.py
```
`package.py` writes `achernar_lyrics.hmod` and copies the helper to `%APPDATA%\achernar\AchernarLyrics\`; then do steps 2-4.

## How to use
1. **Start a song** in Spotify (free is fine) or any player that shows in the Windows media overlay. Check with `lyrics-desktop.exe --probe`.
2. **Start Horizon** on an instance that has the mod on. The mod starts the helper by itself the first time the game draws unpaused (press Esc if the game starts paused; it also pauses when its window loses focus). The helper closes when the game closes.
3. Lyrics appear on the HUD. Change everything in **Options -> Mods -> Achernar Lyrics**. The settings are in groups, in this order:
   - **[Basics]** show lyrics, where (HUD, world or both), a preset, sync offset. Start here: pick a preset and a place.
   - **[Text]** text style (plain, outline, neon, embossed, retro), colour (solid, gradient, rainbow, album cover), size, layout (lines, one line, words), bold, uppercase, background, crisp text, karaoke, previous / next line.
   - **[Widget]** the player card (Card / Compact / Minimal) with cover art: position, scale, opacity, colours, progress bar. `/lyrics edit` lets you drag it.
   - **[Motion]** enter / exit animations, idle motion, glow, sparkle.
   - **[World]** for lyrics floating in the world: nearest distance, random extra distance, random direction, height, size, follow, keep on screen, teleport.
4. **Chat commands**
   - `/lyrics offset +100`, `/lyrics offset -100`, `/lyrics offset reset` – nudge the timing by 100 ms
   - `/lyrics link <lrclib.net link>` – pin this song to a specific LRCLIB entry when the automatic match is wrong
   - `/lyrics forget` – remove that pinned link
   - `/lyrics edit` – open the editor: drag the widget anywhere, scroll to resize, right-click to reset, Esc to finish
5. **Your own lyrics:** put `<artist> - <title>.lrc` in `%APPDATA%\achernar\AchernarLyrics\data\lyrics`. A local file wins over LRCLIB.

No lyrics showing? The song may have no synced lyrics on LRCLIB. Mod missing from Options -> Mods? Run `native-build` again and allow the mod when the launcher asks.

Optional: run `lyrics-desktop.exe` on its own for a transparent overlay window instead of the in-game lyrics.

See `CLAUDE.md` for details and what was tested in game.

## License
MIT, see `LICENSE`. Lyrics belong to their owners and come from LRCLIB.
