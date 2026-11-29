[![Ubuntu](https://github.com/janreitz/khala/actions/workflows/ubuntu.yml/badge.svg)](https://github.com/janreitz/khala/actions/workflows/ubuntu.yml) [![Fedora](https://github.com/janreitz/khala/actions/workflows/fedora.yml/badge.svg)](https://github.com/janreitz/khala/actions/workflows/fedora.yml) [![Windows](https://github.com/janreitz/khala/actions/workflows/windows.yml/badge.svg)](https://github.com/janreitz/khala/actions/workflows/windows.yml)

# Khala

A lightweight application launcher and file finder for Linux (X11 and Wayland) and Windows.

- **File search**: Default mode - search for files and directories
- **App search**: Prefix with `!` to search for applications only
- **Command mode**: Prefix with `>` to access utility commands
- **Symbol search** (Rust TUI, `khala-tui`): Prefix with `:` to search definitions (functions, types, constants, fields...) of the git repository you're in (or the current directory, or the `--root` directories). Needs [universal-ctags](https://github.com/universal-ctags/ctags) (`apt install universal-ctags`, `dnf install ctags`); the symbols are indexed once per session when `:` is first typed. `ctrl+e` (with `--emit`) edits at the definition, `ctrl+u` searches its usages with `#`.
- **Git lens** (experimental, terminal frontend `khala-tui` only): Prefix with `@` to list the changed files, recent commits and branches of the repository you're in, with the diff in the preview. Enter opens a changed file (with `--emit`: inserts its path, Ctrl+E edits it at the hunk shown); on a commit it copies or inserts the hash, on a branch it copies the name or (with `--emit`) runs `git switch`. Ctrl+S stages/unstages a change. Needs `git` on the PATH.
- **Directory jumping** (Rust TUI, zsh): `shell/khala.zsh` counts every directory you `cd` into (`khala-tui --record DIR` from a chpwd hook), so the places you work in rank first in every khala search, like zoxide. Its `khala-jump` widget (`bindkey '\ej' khala-jump`) runs `khala-tui --emit --dirs`: directories only, the most visited first, Enter cds there.
- **Custom commands**: Define your own utility commands and file actions
- **Custom sources** (Rust frontends): Search anything a shell command can list (SSH hosts, tmux sessions, bookmarks, ...) with `;`, from any shell command that prints JSON lines
- **Responsive design**: Scales with your screen size

## Usage

Khala defaults to `background_mode` on X11 and Windows. It registers a global pop-up hotkey (default `Alt+Space`, configurable) and stays in the background.
Wayland doesn't allow programs to register global hotkeys, so you need to manually register a global hotkey to launch the program. With a fast SSD, the difference between starting/exiting and pop-up/hide should be acceptable.

- **Arrow keys**: Navigate through results
- **Tab/Right**: Open context menu for additional actions
- **Left**: Close context menu
- **Up/Down/Scroll**: Cycle through search results
- **Up**: From the query input to cycle through search history
- **Enter/Click**: Execute selected action
- **Escape**: Close/Minimize
- **Ctrl+q**: Quit/Exit
- **Hotkeys**: Hotkeys are indicated in the search results. Hotkeys for file actions (for example `Ctrl+Enter` for open containing folder) can be invoked for the selected item while in file search.

## Configuration

Khala creates a configuration file at `~/.config/khala/config.ini` and populates it with the default values for all available settings. Feel free to modify. The config will be overwritten with the successfully parsed values on exit, so avoid making edits while Khala runs.

### Custom Commands

You can define custom commands by creating `*.ini` files in `~/.config/khala/commands/`. Each command file should follow this format:

```ini
# Comments must be on their own line; everything after `=` is part of the value.
# The name shown in search results
title=My Custom Action
description=Description of what this does
# Custom commands are executed in the shell
# You can access these environment variables when action_type is file or directory:
# FILEPATH, FILENAME, PARENT_DIR, EXTENSION
shell_cmd=echo "Hello World"

# Action type determines where this command appears:
# - file: Shown in file context menus only
# - directory: Shown in directory context menus only
# - utility: Shown in command search (>) only
action_type=utility

# Optional: Override the default shell for this command
# If not specified, uses the default_shell from config.ini
# shell=/bin/bash

# Capture command stdout and copy to clipboard
stdout_to_clipboard=true
```

The default shell can be configured globally in `config.ini`:
```ini
# Shell used to execute custom commands (default: "sh" on Linux, "cmd.exe" on Windows)
default_shell=sh
```

#### Examples

```ini
# ~/.config/khala/commands/open_with_code.ini
title=Code
description=Open File in VS Code
shell_cmd=code "$FILEPATH"
action_type=file
```

```ini
# ~/.config/khala/commands/archive_directory.ini
title=Archive Directory
description=Create a tar.gz archive of this directory
shell_cmd=tar -czf "$FILENAME.tar.gz" -C "$PARENT_DIR" "$FILENAME"
action_type=directory
```

```ini
# ~/.config/khala/commands/generate_password.ini
title=Generate Password
description=Generate 16-character password and copy to clipboard
shell_cmd=openssl rand -base64 16 | tr -d '\n'
action_type=utility
stdout_to_clipboard=true
```

There are more examples in `commands` that will be installed to the default data dir (`/usr/local/share/khala`). You can change the install location via cmake, for example `-DCMAKE_INSTALL_PREFIX=$HOME/.local`.

### Custom Sources

*Rust frontends (`khala-tui`, `khala-egui`) only.* Custom commands add actions; custom sources add *items*. A source is an `*.ini` file in `~/.config/khala/sources/` whose `list_cmd` prints one JSON object per line:

```text
{"title":"staging-db","description":"10.0.4.12","id":"staging-db"}
{"title":"Staging dashboard","description":"grafana","url":"https://grafana.example.net/d/stg"}
{"title":"infra-stage","path":"~/work/infra-stage"}
```

`title` is required; `description`, `id`, `path` and `url` are optional. Lines that aren't such an object are skipped (the status line counts them). Items with a `path` behave like files: file actions, file preview, and in `khala-tui --emit` Enter inserts the path. The others run the source's `action`.

```ini
# ~/.config/khala/sources/ssh.ini
# The name shown in the status line; the file name (ssh) identifies the source
title=ssh
# Prints the items, run with default_shell (or shell=...). Lines ending in \ continue.
list_cmd=awk '/^Host /{print $2}' ~/.ssh/config \
  | jq -Rc '{title:., id:.}'
# Run on Enter for items without a path. It sees ID (the id, else the title),
# TITLE, DESCRIPTION, URL and, for items with a path, ITEM_PATH/FILEPATH.
action=ssh "$ID"
# Optional: its stdout is the preview of an item (same variables). Without it
# the preview lists the item's fields.
preview_cmd=ssh -G "$ID" | head -20
# Seconds to keep the list (also across runs of khala-tui, cached in
# ~/.local/share/khala/sources); 0 runs list_cmd again on every activation
refresh=300
# `;ssh stag` searches only this source; `;stag` searches all sources
prefix=ssh
# Also rank these items in plain file search (default false)
mix=true
# Optional: the short tag in front of the items (default: the title, 5
# characters at most) and its color (red, green, yellow, blue, magenta, cyan)
tag=ssh
color=green
# enabled=false turns off an installed source of the same file name
```

- `;` searches the items of all sources, `;<prefix> query` only the one with that prefix (`;` because `!`, `>`, `#` are taken, and `@`, `:` are planned). Ranking is the same fuzzy match as everywhere, over title and description.
- With `mix=true`, the 10 best matches of a non-empty query join the file results, merged by score, with a tag column in front of every row.
- `list_cmd` runs in the background and never blocks typing. A failing command shows up as an error item in source search; the rest of khala keeps working.
- Enter on an item without a path: `khala-tui` runs the action in the terminal (so `ssh` and `tmux attach` work); with `--emit` it is put on the command line with the values filled in (`ssh staging-db`), so it lands in your history; the GUI runs it detached, so there an action should open its own window. Items without an action open their `url`, or copy their title. Tab shows the actions: run, copy title/URL/id.
- Each item has a stable key, `source:<file name>:<id or title>`.

Sources in the data dir (`share/khala/sources/`, next to the commands) are loaded too; put `enabled=false` in a file of the same name in `~/.config/khala/sources/` to turn one off.

### Themes

You can customize the appearance by selecting one of the default themes (`default-light`, `default-dark`, `tomorrow-night-eighties`, `gruvbox-dark`, `nord`, `solarized-light`).

You can create your own themes by placing `.ini` files in:
- System-wide: `${PREFIX}/share/khala/themes/`
- User-specific: `~/.config/khala/themes/` (User themes override system themes with the same name.)

```ini
# My Custom Theme
input_background_color=#RRGGBB
background_color=#RRGGBB
border_color=#RRGGBB
text_color=#RRGGBB
selection_color=#RRGGBB
selection_text_color=#RRGGBB
description_color=#RRGGBB
selection_description_color=#RRGGBB
```

Colors can be specified in hex format:
- `#RGB` - Short form (e.g., `#F00` for red)
- `#RGBA` - Short form with alpha
- `#RRGGBB` - Standard form (e.g., `#FF0000` for red)
- `#RRGGBBAA` - Standard form with alpha


## Build from source


### Windows
The Windows build relies on native win32 APIs, so no dependencies beyond Visual Studio 2022+ and its CMake integration. Make sure to set `PLATFORM=win32` in the Visual Studio CMake Settings, or directly in the `CMakeLists.txt`.


### Linux 

The project requires a C++ compiler with C++23 support (GCC 13+, Clang 14+), CMake 3.20+, pkg-config, as well as Cairo (2D Graphics) and Pango (Text rendering) development libraries.

**For `-DPLATFROM=X11`:** X11 development libraries and extension to detect multi-monitor setups

```bash
# Ubuntu/Debian
sudo apt-get install cmake build-essential libcairo2-dev libpango1.0-dev libx11-dev libxrandr-dev pkg-config
```

```bash
# Fedora/RHEL/CentOS
dnf install cmake gcc-c++ cairo-devel pango-devel libX11-devel libXrandr-devel pkgconfig
```

**For `-DPLATFROM=wayland`:** Wayland development libraries, Wayland protocols, xkbcommon development libraries

```bash
# Ubuntu/Debian
sudo apt-get install cmake build-essential libcairo2-dev libpango1.0-dev libwayland-dev wayland-protocols libxkbcommon-dev pkg-config
```
```bash
# Fedora/RHEL/CentOS
dnf install -y cmake gcc-c++ cairo-devel pango-devel wayland-devel wayland-protocols-devel libxkbcommon-devel pkgconfig
```

**To build:**
```bash
git clone <repository-url>
cd khala
cmake -S . -B build -DPLATFORM=[x11|wayland]
cmake --build build
```
