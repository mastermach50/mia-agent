# Bootleg Claude Provider

An LLM Provider that instead of using an API sends the message to the claude web chat app (https://claude.ai) via CDP and fetches the responses from there.

On each completion call the full data that is usually sent to the LLM API (message history, tool schema, metadata etc) is pasted into a new claude chat and an extra instruction is typed out instructing it to produce the next message in this message history.

The model listing stuff and model capabilities of the provider can be hardcoded based on the capabilites of types of models available in claude web chat for free.

# Implementation Details
- The provider is implemented in src/providers/bootleg_claude.rs
- CDP is implemented manually
- The chrome profile used for this lives at AppConfig::tree().bootleg_profile_dir
- Use headed chromium for everything, not google-chrome
- Set the context length as 200k (hardcoded)
- Add a command called `mia bootleg login` that simply opens the browser at the bootleg chrome profile used for this so that the user can login.
- Image attachments are not supported: image data is omitted from the prompt payload and replaced with a text note.