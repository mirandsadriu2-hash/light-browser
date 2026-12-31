<img src="assets/logo.png" width="96" alt="">

# Light Browser

A small Windows web browser that uses less memory. It is written in Rust with a native Windows interface, and shows pages with WebView2, the engine of Microsoft Edge.

## Features

- **Sleeping tabs.** Tabs you are not using are paused after a minute and unloaded after five, or sooner when more than three are loaded. Tabs that play sound, download or hold a call keep running, and tabs with unsaved text are never unloaded.
- **Keep active.** One button beside the address, and that tab never sleeps.
- **Memory counter** in the toolbar.
- **Ad and tracker blocking** with EasyList and EasyPrivacy. It can be turned off per site.
- **Bookmarks, history and top sites** one click away, plus address and search suggestions.
- **Import** of bookmarks, history and searches from other browsers. Passwords are not imported.
- **Videos resume** where you stopped.
- **Liquid glass** over one of five background pictures, or plain colours.
- **Light and dark theme**, or the same as Windows.
- **Extensions.** Install Chrome extensions from the Chrome Web Store, from another browser on the PC, or from a file. Not every extension works.
- **Updates itself** from this project's GitHub releases. You can turn that off in Settings.
- **AI control (MCP)**, off by default. See below.

## Memory use

Measured once on one PC with the same pages in both browsers. Your numbers will differ.

| Open tabs | Chrome | Light Browser |
| --- | --- | --- |
| 1 | 241–257 MB | 124–132 MB |
| 10 | 1866 MB | 1040 MB |

## Install

Download `LightBrowserSetup.exe` from the Releases page and run it. It installs for the current user only, so it needs no administrator rights, and downloads WebView2 from Microsoft if it is missing.

The installer is not code-signed, so Windows SmartScreen may show a warning.

## Build

You need Windows 10 or 11, [Rust](https://rustup.rs) (MSVC toolchain) and the Visual Studio C++ Build Tools.

```powershell
.\build.ps1
```

This writes `LightBrowser.exe` and `LightBrowserSetup.exe` to `dist`. Run the unit tests with `cargo test`.

## AI control

Turn on AI control in Settings, then register the browser as an MCP server. For Claude Code:

```powershell
claude mcp add --scope user light-browser -- "$env:LOCALAPPDATA\Programs\LightBrowser\LightBrowser.exe" --mcp
```

An AI sees only the tabs it opened and the tabs you share with it. It cannot fill in passwords or card details, or open your history and settings. In its tabs it uses the same sign-ins as you.

## Your data

History, bookmarks, searches and settings stay on your PC, in `%LOCALAPPDATA%\LightBrowser`.
