# Bootleg Claude Provider

An LLM Provider that instead of using an API sends the message to the claude web chat app (https://claude.ai) via CDP and fetches the responses from there.

On each completion call the full data that is usually sent to the LLM API (message history, tool schema, metadata etc) is pasted into a new claude chat and an extra instruction is typed out instructing it to produce the next message in this message history.

# Implementation Details
- The provider is implemented in src/providers/bootleg_claude.rs
- The chromiumoxide crate is used for CDP
- The chrome profile used for this lives at AppConfig::tree().bootleg_profile_dir
- Add a command called `mia bootlegclaude login` that opens https://claude.ai at using the chrome profile used for this so that the user can login.