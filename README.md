# STARS CLI

An unofficial terminal dashboard for Bilkent STARS/SRS, written in Rust.

## Features

- Browserless password and SMS login with masked inputs.
- Profile sidebar, current courses, weekly timetable, and scheduled exams.
- Keyboard and mouse navigation with responsive tables.
- In-memory sessions; no saved credentials, cookies, or academic records.

## Install

Works on Linux, macOS, and Windows. Needs [Rust](https://rustup.rs).

```bash
cargo install --path .    # puts `srs` in ~/.cargo/bin
```

Use a terminal with Unicode support (any Linux terminal, macOS Terminal or iTerm2, Windows Terminal).

## Use

```bash
srs              # open the terminal dashboard
srs --classic    # line-based login flow
srs --help       # show usage
```

| Screen    | Keys |
| --------- | ---- |
| Login     | `Tab`/`↑↓` move · `Enter` sign in / verify · `Ctrl+R` fresh login · `Esc` quit |
| Dashboard | `1`–`3` switch tab · `Tab` switch focus · `↑↓←→`/`hjkl` move · `r` refresh · `l` logout · `q` quit |

Mouse selection and scrolling are supported. Logout clears the in-memory session.

## Code

| File | Role |
| ---- | ---- |
| `src/main.rs`         | argument handling, terminal setup |
| `src/client.rs`       | HTTP client, redirect/host checks, HTML parsers, `--classic` mode |
| `src/presentation.rs` | schedule cleanup, column sizing, cell wrapping |
| `src/ui.rs`           | login screen and dashboard (ratatui) |

Run offline tests:

```bash
cargo test
```

Read-only, personal account access only. This project is not affiliated with
Bilkent University. Changes to SRS page layouts may require parser updates;
local tests do not verify live authentication or every server response.

## License

Apache License 2.0. See [LICENSE](LICENSE).
