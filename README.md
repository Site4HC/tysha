English | [Українська](README.uk.md)

# Tysha

A free Windows app that removes noise from your microphone in real time: keyboard, fan, street, dog.

"Tysha" (Тиша) is Ukrainian for "silence".

> **Status: in development.** It is not ready to use yet.

## How it will work

```
microphone -> Tysha (DeepFilterNet3 neural network) -> CABLE Input -> Discord, Zoom and other apps
```

To pass the clean sound to other apps, you need VB-Cable, a free virtual audio cable. You install it separately from [vb-audio.com](https://vb-audio.com/Cable/). Tysha itself does not need administrator rights, but the VB-Cable installer does, just once. Restart your PC after installing it. Then you choose "CABLE Output" as the microphone in Discord or Zoom.

Other programs must not play sound into "CABLE Input". If they do, people will hear that sound together with your voice. Check the settings of your sound software: SteelSeries Sonar, for example, may pick CABLE Input by itself as the output for Game and Chat.

The sound is processed only on your computer. Tysha makes no network requests and never saves the sound to disk.

## Planned for version 1.0

- Noise removal with a delay of up to 130 ms from the microphone to CABLE Output. The goal is 100 ms.
- A tray icon to turn it on and off.
- A settings window: microphone, strength, level meters, and a way to hear yourself.
- A global hotkey and start with Windows.
- One .exe file that runs without administrator rights.

## Building

You need [Rust](https://rustup.rs) and Visual Studio Build Tools with the C++ components.

```powershell
cargo build --release
```

The result is `target\release\Tysha.exe`. For now it does nothing: the parts that already work are in `tysha-cli.exe`, a command-line tool for development.

## Development

The code is written with [Claude Code](https://claude.com/claude-code). The project owner makes the decisions and tests on a real PC. Every change goes through automated tests and CI.

The reasons behind the main decisions are in [docs/decisions](docs/decisions) (in Ukrainian).

## License

[MIT](LICENSE)
