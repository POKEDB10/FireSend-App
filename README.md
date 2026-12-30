# FireSend

Free, fast file transfer between your PC and your servers: SFTP, FTP, FTPS, WebDAV and S3. An app for Windows, and a command line for Windows and Linux.

**[Website](https://firesend.pokedb.site) · [Download](https://firesend.pokedb.site/download) · [Guide](https://firesend.pokedb.site/help) · [Command line](https://firesend.pokedb.site/cli)**

![The app: files on the PC on the left, files on the server on the right, transfers below](docs/firesend.webp)

## What it does

- Your PC on the left, the server on the right: drag files across.
- One big file goes over several connections at once, many small files share one.
- An interrupted transfer goes on where it stopped. The old file stays until the new one has arrived.
- On SFTP servers that allow commands, it compares the SHA-256 of what it sent or fetched.
- Edit files on the server, compare and sync two folders, watch a folder, open a terminal next to your files.
- Host keys are checked at every connection. Passwords go into the password store of your system.
- An MCP server, off until you set it up, lets AI assistants work with your servers inside the limits you choose.

It is still in testing: the versions are called "test release". What it can't do yet is on the [features page](https://firesend.pokedb.site/features).

## Install

| | |
|---|---|
| Windows app | [Download](https://firesend.pokedb.site/download) the setup, or the portable copy |
| Command line, Windows | `irm https://firesend.pokedb.site/install.ps1 \| iex` |
| Command line, Linux | `curl -fsSL https://firesend.pokedb.site/install.sh \| sh` |

```sh
firesend add web mia@example.com      # save your server as "web"
firesend put site.zip web:/var/www/   # upload
firesend sync ./site web:/var/www     # send only what is new
```

To remove the app, use the Windows settings. Its uninstaller can delete your saved servers and passwords too, if you tick the box.

## Build it yourself

You need [Rust](https://rustup.rs) 1.89 or newer and [Node.js](https://nodejs.org) 20 or newer. On Windows also the Visual Studio C++ build tools and [Perl](https://strawberryperl.com) (for OpenSSL).

```sh
cd frontend
npm ci
npm run desktop:dev      # start the app
npm run desktop:build    # Windows: setup in src-tauri/target/x86_64-pc-windows-msvc/release/bundle/nsis
```

Linux needs the [packages Tauri lists](https://v2.tauri.app/start/prerequisites/#linux). `sh tools/build-linux-cli.sh` builds the command line alone.

| Folder | What is in it |
|---|---|
| `frontend/src` | the window: React |
| `frontend/src-tauri/src` | connections, transfers, database, command line, MCP server: Rust |
| `frontend/src-tauri/tests` | tests against real SFTP servers |
| `tools` | build scripts, the test server, the Microsoft Store package |

Tests: `npm run lint` and `npm test -- --no-file-parallelism` in `frontend`; `cargo nextest run --profile ci` in `frontend/src-tauri` (needs Python with `asyncssh`). GitHub runs them for every change. More in [CONTRIBUTING.md](CONTRIBUTING.md).

## Code signing policy

FireSend's Windows programs are not signed yet. We want the SignPath Foundation to sign them, which does it for free for open source programs. Who does what, and what will be signed: [code signing policy](https://firesend.pokedb.site/code-signing).

## Privacy

No account, no ads, no usage data. FireSend talks to the servers you enter, and asks firesend.pokedb.site for the number of the newest version. [Privacy policy](https://firesend.pokedb.site/privacy)

## Licence

[GPL-3.0-or-later](LICENSE). Security problem? See [SECURITY.md](SECURITY.md).
