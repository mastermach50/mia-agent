## v0.3.0
### Breaking Changes
- Renamed model.name to model.id in config.

## v0.2.4
### Added
- New provider __Nvidia NIM__.
- Added AGENTS.md parsing support.
- Added scroll keybindings (PageUp, PageDown, Home, End).

### Fixed
- Fixed status being cleared after requesting permission and getting any response.

## v0.2.3
### Added
- The scrollbar will not be shown when in selection mode so that multiline text can be selected properly.
- Exponential backoff to wait through API rate limits instead to ending agent turn.

### Fixed
- Fixed token usage counts not being loaded when a session is loaded.
- Fixed bug where `/copylast` copies the user message if it is the last one instead of the assistant message.
- Fixed in some rare cases status updates not appearing on the statusbar

## v0.2.2
### Added
- Added section selection arguments to `mia setup`.
- Added scrollbar to tui.
- Added auto re-rendering of message content on terminal resize.
- Added `tui.render_markdown` option to config.
- Added `tui.show_tool_output` option to config.
- Added new provider __Opencode Zen__.
- Added new `/copylast`, `/reasoning` commands.
- Added tab completion for commands.
- Added selection mode indicator.

### Fixed
- Improved tui performance.
- Fixed bug where after cancelling a permission request the status is set to waiting instead of empty.
- Scrolling with mouse and also selecting text.

## v0.2.1
### Added
- New `doc_create` tool to directly create documents.
- Tool ouputs fully visible in chat.

### Fixed
- Shift key not being resolved properly in tui input.

## v0.2.0
### Added
- __New ratatui based tui is the default tui__.
    - The old tui can still be accessed using a hidden command `mia old-tui`
    - Token usage display.
    - Session history redrawing.
    - Full featured text input.
    - new `/yolo` command in tui to always respond yes to permission requests.
- New `doc_convert` tool that allows the agent access to pandoc.

### Fixed
- Issues with listing models during setup on some providers.
- `mia model list` failing if no `--max-price` or `--free` was not provided.

## v0.1.5
### Added
- More LLM providers
    - Google AI Studio
    - Groq
    - Cerebras
- Updated system prompts to make the agent more intelligent.
- New `mia session clear` command.
- Added experimental ratatui ui (`mia ratatui`).

### Changed
- Changed, session structure, older sessions will be invalid.

## v0.1.4
### Added
- Added experimental streaming support.
    - new `streaming` option in config.

### Changed
- Changed, session structure, older sessions will be invalid.

## v0.1.3
### Added
- `mia setup` command to quickly setup the agent.

### Fixed
- tui `/model` command output formatting.

### Removed
- Removed the `document` section from `config.toml` and moved it to the internal config. If it is present in an existing config then that section is ignored by the parser.

## v0.1.2
### Added
- `--free` to `mia model list` that is equivalent to `--max-price 0`.
- `mia models` is now an alias for `mia model`.
- Non overwriting sessions.
- `mia sessions list` to view all sessions.

### Fixed
- `--max-price` not evaluating properly

## v0.1.1
### Added
- Multiline inputs (Shift+Enter/Alt+Enter) and file pasting in tui.
- GitHub action for release builds.

### Fixed
- Race condition in Ctrl-C handler in `agent_loop::run_agent`.
- Fix changes requested by clippy.

### Removed
- Gateway code (for now, will be made soon).

## v0.1.0 Initial Release
The first release of Mia Agent. Currently it has:

- Working TUI
- OpenAI API Compatibility
- Agent Tools
- And many more...
