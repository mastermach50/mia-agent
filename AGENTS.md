# About
This is the repository of mia-agent, a custom agent build from scratch in rust.
The repo requires a clear seperation between the UIs and the core agent infrastructure.
The main UI is a TUI.
The tools and llm providers for the agent are written as modular component accessed via a registry.

# Special Instructions
- Never use the git command, modify git related files or interact with git in any way. You should never control the vcs.
- Make a comment at the top of any AI generated file indicating the agent and model that created that file.