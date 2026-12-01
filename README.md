# rustab

Control browser tabs from the terminal. Rust replacement for [brotab](https://github.com/balta2ar/brotab).

```sh
$ rustab list
b.18452.42    GitHub - rustab    https://github.com/carjorvaz/rustab
f.20881.12    Reddit             https://www.reddit.com
$ rustab list | grep Reddit | rustab close
```

Supports Chrome, Brave, Chromium, Edge, Vivaldi, Firefox, Zen, and Orion on Linux and macOS.

## Install

Add `inputs.rustab.url = "github:carjorvaz/rustab";` to your flake. With Home Manager:

```nix
let
  rustab = inputs.rustab.packages.${pkgs.stdenv.hostPlatform.system}.default;
in {
  home.packages = [ rustab ];
  programs.brave.nativeMessagingHosts = [ rustab ];
  programs.firefox = {
    nativeMessagingHosts = [ rustab ];
    profiles.default.extensions.packages = [ rustab.firefoxExtension ];
  };
}
```

- **Chrome / Brave**: `nix build github:carjorvaz/rustab#chrome-extension` and load in `chrome://extensions` (or `--load-extension=${rustab.chromeExtension}` on Linux); run `rustab install` on macOS.
- **Orion**: `nix build github:carjorvaz/rustab#orion-extension`, load via `Tools > Extensions > Install from Disk`, then run `rustab install`.
- **Manual**: `cargo build --release && ./target/release/rustab install`, then load an extension above or `extensions/firefox-signed/rustab@rustab.dev.xpi`.

## Usage

```sh
rustab list [-b <browser>] [-f json]
rustab windows [-b <browser>] [-f json]
rustab close [tab-id]...                              # reads stdin if omitted
rustab move --to-window <win-id> [--verify] [tab-id]...
rustab move --to-tab <tab-id> [tab-id]...
rustab activate <tab-id>
rustab open [-b <browser>] [--window <win-id>] <url>
rustab synced list -b orion [--archived]              # read-only macOS sync cache
rustab clients
rustab doctor
rustab install [--chrome-extension-id <id>]
```

## Dev

```sh
nix develop -c ./scripts/validate fast
nix develop -c ./scripts/validate full
nix develop -c just bench
```

Tagging `vX.Y.Z` matching `Cargo.toml` and the extension manifests cuts a release via `.github/workflows/release.yml`.

## License

AGPL-3.0-or-later
