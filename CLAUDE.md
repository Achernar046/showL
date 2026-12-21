# Lyrics for Horizon — Rust

## Goal
Show **synced lyrics** inside **Horizon** on PC. Horizon (https://playhorizon.dev) is Minecraft Java Edition 26.3
rewritten in Rust, with its own launcher and native Rust mods (`.hmod`).

Windows 10/11 PC and the Horizon launcher only. Music source: Spotify free account (no Premium) or any player that exposes media info to Windows.

## Constraints
- No Spotify Premium → do not use the Spotify Web API.
- Personal use; never commit tokens/user data. Don't read the launcher's `accounts.json`.

## Layout
```
crates/lyrics-core/      LRC parser, sync, LRCLIB client, disk cache, config (unit tests)
crates/lyrics-desktop/   Windows media source (GSMTC); default: transparent overlay window,
                         --feed: prints one tab-separated frame per update for the mod (see Helper protocol), --probe: debug
horizon-mod/             native mod, std only: starts the helper with --feed; draws the widget, HUD and world lyrics
scripts/package.py       builds achernar_lyrics.hmod and copies the helper exe to %APPDATA%\achernar\AchernarLyrics\
```

## Build and check
```
cargo test
cargo build --release -p lyrics-desktop
python scripts/package.py
"E:\Horizon Launcher\horizon-launcher.exe" native-build horizon-mod --instance <test instance>
```
`native-build` changes which build that instance plays, so test on a throwaway instance (`instance create`).

## Horizon mod notes
- `horizon-mod.toml` `[native] horizon` pins one game commit; update it (and `Cargo.lock` via `native-lock`) when Horizon updates.
- The mod API is described in `%APPDATA%\horizon-launcher\native\sdk\<commit>\surface.json`.
- Installed mods live in `<game folder>\horizon-native-mods\`, switched on by `mod.<id>:true` in `horizon-mods.txt`.
- The launcher compiles mods with its own GNU Rust and no C compiler on PATH; keeping the mod std-only avoids that.

## LRCLIB
`GET /api/get`, fallback `/api/search`; docs at https://lrclib.net/docs.txt. User-Agent `AchernarLyrics/0.1 (+https://achernar.club)`.
Local override: `<artist> - <title>.lrc` in the app's data `lyrics` folder.

## Tested in game (2026-12-21, throwaway instance)
Mod loads, starts the helper, draws prev/current/next on the HUD, advances with the song, `♪` gap works,
helper exits when the game is killed. The game pauses when its window loses focus and the mod hides the HUD
while paused. Thai is out of scope: the game's font misplaces Thai vowels and tone marks, and the overlay window has no Thai font.

## Mod features (modelled on the option list of the Forge "Show the Lyrics" mod; none of its code is used)
Settings (Options -> Mods): HUD / world / both, player widget (position, scale, opacity), accent colour (white / custom /
rainbow), line animation (fade, rise, drop, typewriter, optionally timed to the song), karaoke fill, instrumental countdown,
previous / next line, sync offset +-3 s, HUD size and height, world distance / height / size / side spread / keep on screen.
Chat: `/lyrics offset +100|-100|reset`, `/lyrics link <lrclib.net link>` (pins this song to that entry), `/lyrics forget`.
World mode is a projected billboard (`host.project` returns NDC; `Camera.position` is already the eye), not a real 3D draw,
so it always draws over blocks. Not possible or not wanted: album-art colour (no cover access), Etched / Barrel Roll /
Flashback options (those mods don't exist on Horizon), Sinhala / Dhivehi romanising.
Helper protocol: `--feed` prints `2 \t playing \t pos \t dur \t title \t artist \t status \t start \t end \t prev \t cur \t next`
(plus `msg \t text` lines) and reads `offset <ms>`, `link <x>`, `forget` on stdin. Pinned links: `<cache dir>\links.json`.
In-game check of the new mod (2026-12-21): HUD and widget with a real Spotify song; world mode checked by logged numbers
only (screen capture stopped working), animations / countdown / commands not looked at in game.

## Second tranche (2026-12-21)
Cover art (helper decodes the GSMTC thumbnail to 64x64, sends `img\tW\tH\thex`; the mod makes a dynamic texture
`achernar_lyrics:cover`), widget styles Card / Compact / Minimal, colour modes (solid, gradient, flowing rainbow, rainbow by
line, album), layouts Lines / One line / Words, enter + exit animations, bold / uppercase / shadow / background, 10 presets.
Checked in game: Card widget, HUD lines, karaoke fill. Not seen: the cover itself (blank in the one capture; the code now
draws both sprite name forms), the other styles / presets / animations. Screen capture is flaky: other windows keep focus.
Not done: in-game settings screen with preview and dragging, My Looks, fonts, Glow / Sparkle, Words+ / Stack / Scatter, party
and PvP effects, see-through / speed lead / follow / teleport. `native-build` for a NEW instance now fails: the Dec 20
Horizon update's mod tools are refused by launcher 0.2.109; pass `--version <old native build>` to test.

## Third tranche (2026-12-21)
World: line width wrap, face player (off = squeezes sideways as you walk round, hidden from behind), speed lead, follow when /
follow you, height dead zone, keep on screen with return speed, teleport stay / jump / glide. Animations: enter Wave, exit
Backspace / Word by word / Wave / Drift, typewriter speed, idle motion (wave, bounce, shake, pulse, float, sway) with speed and
size, glow, sparkle. Compiles; NOT looked at in game (the game could not be brought to the front, and it pauses unfocused).
Impossible with the 2D draw API: see through walls / shadow through walls (always drawn over blocks).
