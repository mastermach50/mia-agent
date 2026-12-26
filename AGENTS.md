# About
This is the repository of mia-agent, a custom agent build from scratch in rust.
The repo requires a clear seperation between the UIs and the core agent infrastructure.
The main UI is a TUI.
The tools and llm providers for the agent are written as modular component accessed via a registry.

# Important Files and Folders
src/providers.rs - Specifies the structure that a providers must implement.
src/agent_tools.rs - Specifies the structure that a tools must implement.
src/docs - Docs related to implemented tools and certain providers. These must be updated when updating respective code.

# Current Situation
Implementing more features for v0.3 release, therefore don't modify CHANGELOG.md that will be done at the end.
TODO.md is only for the human author, don't try to implement anything present in it without the user telling you to do so.

# Special Instructions
- Never use the git command, modify git related files or interact with git in any way. You should never control the vcs.
- Make a comment at the top of any AI generated file indicating the agent and model that created that file.