# rustab

Browser tab management from the terminal. A Rust replacement for [brotab](https://github.com/balta2ar/brotab).

Particularly useful with AI coding tools like Claude Code — lets your AI assistant list, search, open, and close browser tabs programmatically.

```
$ rustab list
b.18452.42    GitHub - rustab      https://github.com/user/rustab
b.18452.99    Nix manual           https://nixos.org/manual/nix/stable/
f.20881.12    Reddit               https://www.reddit.com
$ rustab list | grep Reddit | rustab close
```

## Features

- List, close, move, activate, and open browser tabs from the CLI
- List browser windows and target tab operations by window
- Supports Chrome, Brave, Firefox, Chromium, Orion, Edge, Vivaldi, Zen
- List read-only synced Orion tabs from local macOS state
- Pipe-friendly: `rustab list | grep pattern | rustab close`
- TSV and JSON output formats
- Multiple concurrent browsers
- Linux and macOS native messaging support
- Nix/flake-native packaging

## Architecture

```text
rustab CLI <--Unix socket--> rustab-mediator <--stdio native messaging--> browser extension <--browser tabs/windows APIs--> browser
```

Each connected browser instance spawns its own `rustab-mediator` process exposing a per-user Unix socket under `/tmp/rustab-{uid}/`. Treat tab and window IDs printed by `rustab list` and `rustab windows` as opaque command tokens; copy them into subsequent commands unchanged.

## Installation

### Nix / Home Manager

Add rustab as a flake input:

```nix
{
  inputs.rustab.url = "github:carjorvaz/rustab";
  inputs.rustab.inputs.nixpkgs.follows = "nixpkgs";
}
```

The flake exposes the CLI/native-host package (`default`) and staged browser extension packages (`chrome-extension`, `orion-extension`, `firefox-extension`).

#### Brave / Chrome / Chromium

Install the native host package and load the staged Chromium extension package for your browser. For example, with Home Manager's Chromium-family modules:

```nix
let
  rustab = inputs.rustab.packages.${pkgs.stdenv.hostPlatform.system}.default;
in {
  home.packages = [ rustab ];

  programs.brave = {
    enable = true;
    nativeMessagingHosts = [ rustab ];
  };
}
```

On Linux, browser wrappers can also load the staged unpacked extension with `--load-extension=${inputs.rustab.packages.${system}.chrome-extension}`. On macOS, load the staged package once from the browser's extensions page, then run `rustab install` for native-host manifests.

#### Orion

On macOS, load the flake's `orion-extension` package with Orion's `Tools > Extensions > Install from Disk` flow, then run `rustab install` to write Orion's native-messaging host manifest.

`rustab synced list --browser orion` is read-only and uses Orion's local macOS sync cache.

#### Managed Chromium Distribution

For managed Chromium/enterprise installs, use the release helper instead of hand-assembling CRX/update-feed files:

```sh
nix run .#package-chromium-release -- --help
```

#### Firefox / Zen

```nix
let
  rustab = inputs.rustab.packages.${pkgs.stdenv.hostPlatform.system}.default;
in
programs.firefox = {
  nativeMessagingHosts = [ rustab ];
  profiles.default.extensions.packages = [ rustab.firefoxExtension ];
};
```

### Manual

```sh
cargo build --release
./target/release/rustab install
```

For unpacked installs, load a staged extension package rather than a raw per-browser source directory:

```sh
nix build .#chrome-extension .#orion-extension
```

- **Chrome/Brave**: load `result` from `chrome://extensions` or `brave://extensions`
- **Orion**: load `result-1` in `Tools > Extensions > Install from Disk`
- **Firefox**: open the signed XPI from `extensions/firefox-signed/`

`rustab install` uses the built-in Chromium extension ID by default. If you are testing a custom unpacked Chromium extension build with a different ID, pass `--chrome-extension-id <ID>`.

## Usage

```
rustab list                                      # list all tabs (TSV)
rustab list --format json                        # list all tabs (JSON)
rustab list --browser brave                      # list tabs from Brave only
rustab windows                                   # list browser windows
rustab windows --format json                     # list windows as JSON
rustab synced list --browser orion               # list synced Orion tabs cached locally on macOS
rustab synced list --browser orion --archived    # inspect the newest non-empty archived Orion sync snapshot
rustab close <tab-id> <tab-id>                   # close tabs printed by rustab list
rustab list | grep github | rustab close         # pipe pattern
rustab move --to-window <window-id> <tab-id>     # move a tab to a window printed by rustab windows
rustab list | grep YouTube | rustab move --to-window <window-id>
rustab move --to-tab <tab-id> <tab-id>           # move a tab to the window containing another tab
rustab move --to-window <window-id> --verify <tab-id>   # move and diff the browser inventory around the move
rustab activate <tab-id>                         # focus a tab
rustab open https://example.com                  # open URL in the first responsive browser
rustab open -b firefox https://x.com             # open in a specific browser
rustab open --window <window-id> https://example.com
rustab clients                                   # show connected browsers, mediator PIDs, and sockets
rustab doctor                                    # diagnose manifests, mediators, and extension support
```

`move` and `close` print a `moved N/M` / `closed N/M` receipt plus a per-tab `failed <id>: <error>` line for stale IDs (for example, tabs closed concurrently mid-batch). `move --verify` snapshots the inventory around a move, reports tabs that appeared or disappeared, and exits non-zero when a requested tab is missing afterward.

`rustab synced list` is intentionally read-only. Today it supports Orion on macOS and `--archived` is a debugging escape hatch for the newest non-empty backup snapshot.

## Development

Use the Nix dev shell for the canonical toolchain (`nix develop`, or `just --list` inside the shell):

```sh
nix develop -c ./scripts/validate fast      # format, version sync, extension JS tests, clippy, nextest
nix develop -c ./scripts/validate full      # fast + nix flake check
nix develop -c ./scripts/validate release   # full + signed Firefox XPI parity check
```

Release and packaging helpers are exposed as flake apps:

```sh
nix run .#refresh-firefox-xpi
nix run .#package-chromium-release -- --help
nix run .#check-version-sync
```

### Release & Public Boundary

- Never commit signing keys (`*.pem`, `.web-ext-credentials`), store credentials, raw browser profiles, local sync databases, or private PII; the only tracked generated release artifact is `extensions/firefox-signed/rustab@rustab.dev.xpi`.
- Before tagging, set **Settings → Pages → Source** to **GitHub Actions**, configure repository secrets `WEB_EXT_API_KEY`, `WEB_EXT_API_SECRET`, and `CHROMIUM_EXTENSION_KEY_PEM` (and optionally set the `RUSTAB_CHROMIUM_BASE_URL` repository variable).
- Pushing a `vX.Y.Z` tag matching `Cargo.toml` and all browser manifests triggers [`.github/workflows/release.yml`](.github/workflows/release.yml) to validate, sign/package the Firefox XPI and Chromium CRX, publish GitHub Release assets, and deploy the Chromium update feed to GitHub Pages.

## License

AGPL-3.0-or-later
