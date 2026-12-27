# Agent Tools

## Implementation rules
- Keep the existing Tool trait and ToolRegistry signatures. Changes outside agent_tools/ are only allowed for cross-cutting features such as image attachments.
- Permission class is decided per call:
  - ReadOnly: datetime, fs_read_file, fs_list_dir, fs_tree, fs_search_*, web_*, screenshot
  - Write: fs_write_file, fs_edit_file, fs_file_ops, doc_*, memory, notify
  - Execute: exec_python, exec_shell, bg_proc
- All tool responses must contain a "status" key with value either "success" or "error". If it is an error then it must specify the reason with the key "reason". 
- status is "success" if the tool did its job. A command that ran to completion is "success" even with a non-zero exitcode. A timeout or launch failure is "error" with a reason.
- fs_edit_file: each old_text must match exactly once unless replace_all is true. Otherwise fail and report the match count. Reject overlapping edits.
- Where this section conflicts with a tool's section, this section wins.
- All tools use nerdfont icons for their icons.
- Outputs are never split into stdout and stderr anywhere in the processing, so that the order of the output is preserved.
- All information about what a tool did is returned to the agent, including all info about how a tool failed in case of failure.
- Tools that produce images (currently screenshot) return metadata in the JSON payload and attach the image with ToolContext::attach_image. Images are stored inline in the message history and sent to the model as multimodal content parts after the tool responses of the turn.
- Models that are not vision capable must not be offered image tools; availability reports the reason.
- For any tool that takes in a path as an argument the paths is always expanded to resolve any ~ in it.
- Background processes created are all killed when the program exits using a Drop implementation.
- Background processes must die if the parent process (agent) dies.
- Except exec_python and exec_shell all tools must block any command injection via arguments.
- Memory is two plaintext files, USER.md and SYSTEM.md, in ~/.mia/memories folder. Each fact in the memory is stored as separated by a "§" line between them. When the memory is provided to the agent in the system prompt this character is not included.
- doc_* tools reject the tool_call if any of the path or format values included have ".lua" in them.
- For any tools that call commands the output must include the exit code if exited properly or indicate that the command timed out if it was timed out.
- Memory tool must reject lines containing § symbol or newlines.
- The web_* tools use the Tavily API for its functioning.

## Process
- Observe the current state of the tools before building new ones or rewriting existing ones.
- Add tests for each tool, including its failure cases.
- There are some existing tests in other parts of the project that might fail, ignore them.
- cargo build and cargo clippy must pass before moving on.
- If the spec is ambiguous, ask instead of guessing.

## Common functions (common.rs)
Common functions shared by all tools. This includes:
- expand_tilde:
  - expand any ~ in paths.
- run_cmd:
  - run commands required by any tool.
  - Has the option to stream the output (stdout+stderr) to the user using agent events.
  - Takes in a cancellation token to cancel execution if the agent gets stopped.
  - Takes in a timeout option that limits the maximum time that the command can take to execute.
  - Takes in a cwd option to set the current working directory.
  - Returns the full output of the command (stdout+stderr mixed not separate) and the exitcode if not timed out.
  - If the tool timed out then the partial output and the timeout are returned.
- run_cmd_bg:
  - Takes in the command to run.
  - Takes in the title to set for the command.
  - Takes in a cwd option to set the current working directory.
  - Executes it in the background and stores the details and handle to it.
  - Return the process id.
If some functionality has to be shared between multiple tools then extract it as a function and place it in common.rs

# Tools
## datetime
### Description
Get the current exact time in rfc2822 format. Use this tool whenever exact time is required. The time mentioned in the system prompt might be very out of date so don't rely on it for precise work.

### Output
- status
- datetime
- epoch

---

## doc_convert
### Description
Convert one document format to another. Uses pandoc under the hood. To create new documents use the doc_create tool instead.

### Parameters
- input_path: The path of the file to convert.
- output_path: The output path of the converted file.
- from_format (optional): Override input format detection.
- to_format (optional): Override output format.
- extra_args (optional): Extra flags that can be supplied to pandoc from the allowlist \[--standalone, --toc, --number-sections, --self-contained\].
- overwrite (optional): whether to overwrite existing files. (default: false)

### Availability
If pandoc is available.

### Output
- status
- output_path

---

## doc_create
### Description
Create a document (pdf, docx, odt, html, ...) using markup (markdown, latex, typst). To convert existing documents use the doc_convert tool instead.

### Parameters
- input_format: Source format, one of \[markdown, latex, typst\].
- content: The markup contents.
- output_file: Path of the output file.
- output_format (optional): Override the output format.
- overwrite (optional): whether to overwrite existing files. (default: false)

### Availability
If pandoc, pdflatex and typst are available.

### Output
- status
- output_path

---

## exec_python
### Description
Execute python 3 code to get the output and exit code. Runs in a fresh interpreter, no persistent state. Use for scripting, math and any deterministic processing. If a script is run in the background then the tool immediately returns. The background tasks can be managed using the bg_proc tool.

### Parameters
- code: The code to execute.
- working_dir (optional): The working directory to execute the code in. (default: .)
- timeout_secs (optional): Timeout in seconds. (default:30)
- background (optional): Whether to run the script in the background. (default: false)
- bg_proc_title (optional): The title to give the background process. Required if background is true.

### Availability
If the python command is available (command might vary on windows and linux)

### Output
- status

if not bg and not timed out:
- output
- exitcode
- timed_out (bool)

if not bg and timed out:
- output
- timed_out (bool)

if bg:
- title
- process_id

---

## exec_shell
### Description
Execute a shell command (bash on linux, powershell on windows) to get the output and exit code. Use this to run cli tools. Providing nix_shell_path or nix_shell_packages runs the command inside a nix shell to access external packages or development tools. Use a nix shell if tools that are not installed are required. If a command is run in the background then the tool immediately returns. The background tasks can be managed using the bg_proc tool.

### Parameters
- command: The command to run.
- working_dir (optional): The working directory for the command (default: .).
- timeout_secs (optional): Timeout in seconds. (default:30)
- nix_shell_path (optional): Path to the nix shell/flake. Providing it runs the command inside that shell. Incompatible with nix_shell_packages.
- nix_shell_packages (optional): Array of nix packages to create a custom nix shell to run in. Providing it runs the command inside that shell. Incompatible with nix_shell_path.
- tail (optional): Only return the last n lines of the output.
- background (optional): Whether to run the command in the background. (default: false)
- bg_proc_title (optional): The title to give the background process. Required if background is true.

### Output
- status

if not bg and not timed out:
- output
- exitcode
- timed_out (bool)

if not bg and timed out:
- output
- timed_out (bool)

if bg
- title
- process_id

--- 

## bg_proc
### Description
Manage background processes that were created using exec_python or exec_shell. Can be used to list all processes, get the output from a process or kill a process. Never run the kill operation without listing processes first to get the correct id.

### Parameters
- operation: Operation to perform. One of \[list, output, kill\].
- process_id (optional): The process id to output or kill.

### Output
- status
- operation

if list:
- count
- processes
  - id
  - title
  - status

if output:
- output
- process_status

if kill:
- process_id

--- 

## fs_edit_file
### Description
Edit utf-8 files by specifying the old text and new text. Only the first matched instance of the text is replaced by default. Can do batch edits. Batch edits apply against the original. If even one edit in a batch does not match then the whole edit fails. Prefer this over rewriting files for small changes.

### Parameters
- path: Path of the file to edit.
- edits:
  - old_text: The text to be replaced.
  - new_text: Replacement text.
- replace_all (optional): Replace all instances of the old_text with the new_text. (default: false)

### Output
- status
- path
- edit_applied (int)

---

## fs_file_ops
### Description
Single file operations: move/rename, copy, delete. Move and copy creates missing parent directories. Deleting symlinks only deletes the symlink not its target.

### Parameters
- operation: Operation to perform. One of \[move, copy, delete\].
- source: The source file.
- destination (optional): The destination file. Not required in case of delete, required otherwise.
- overwrite (optional): Whether to overwrite existing files. (default: false)

### Output
- status
- operation
- source
- destination

---

## fs_list_dir
### Description
List the contents of a directory. Will return the filename, filetype, permissions, owner, group, size and modification time.

### Parameters
- path (optional): The path of the directory to list (default: .).

### Output
- status
- count
- entries
  - name
  - type
  - permissions
  - owner
  - group
  - size
  - modified

---

## fs_read_file
### Description
Read any text or document like file. Text files (txt, rtf, csv, source code files etc) are read as is. Document files (pdf, docx, odt, pptx etc) are automatically converted to text first before reading using xberg. Returns a maximum of 100000 characters per read. The offset can be used to read larger files. If a file was converted or truncated then they will be marked so in the response.

### Parameters
- path: Path of the file to read.
- offset (optional): The character offset to start reading from. (default: 0)
- max_chars (optional): Number of characters to read. (default: 10000, max: 100000)

### Output
- status
- path
- content
- content_len_chars
- total_len_chars
- is_converted
- is_truncated

---

## fs_search_dirs
### Description
Find files and directories by name or pattern. Uses regex pattern by default, can use glob. Respects .gitignore and skips hidden files by default. Use when part or full filename is known but not its location.

### Parameters
- pattern: The pattern to search for.
- path (optional): The path to search in. (default: .)
- mode (optional): The type of matching for the pattern. One of \[regex, glob, raw\]. (default: regex)
- max_depth (optional): Recursion limit. (default: 10)
- max_results (optional): Maximum number of results to return. (default: 10, max: 100)
- case_sensitive (optional): Use case sensitive matching. (default: false)
- type (optional): Search for only file, dir or symlink.
- extension (optional): The extension of the files (eg: rs).
- hidden (optional): Include hidden files. (default: false)
- no_ignore (optional): Don't respect the .gitignore file.

### Outputs
- status
- count
- matches
- is_truncated 

---

## fs_search_files
### Description
Search file contents recursively. Respects .gitignore and skips hidden files by default. Uses regex patterns by default. Use this to find a string, function, symbol or pattern in one or across several files.

### Parameters
- pattern: The pattern to search for.
- path (optional): The path or file to search in. (default: .)
- mode (optional): The type of matching for the pattern. One of \[regex, raw\]. (default: regex)
- max_depth (optional): Recursion limit. (default: 10)
- max_results (optional): Maximum number of results to return. (default: 10, max: 100)
- case_sensitive (optional): Use case sensitive matching. (default: false)
- count_only (optional): Only return the count. (default: false)
- word_regexp (optional): Match whole words only. (default: false)
- include_globs (optional): Only search files matching globs.
- exclude_globs (optional): Skip files matching globs.
- hidden (optional): Also search hidden files. (default: false)
- no_ignore (optional): Also search ignored files. (default: false)
- context_lines (optional): How many lines to show before and after the matched line. (default: 0)

### Output
- status

if not count only:
- count
- matches
- is_truncated

if count only:
- count

---

## fs_tree
### Description
Display the directory tree for a given directory. Skips hidden and gitignored files by default.
If something exists beyond max_depth it is reported as truncated.

### Parameters
- path (optional) - Root of the tree (default: .)
- max_depth (optional) - Recursion limit. (default: 5)
- show_hidden (optional) - Show hidden files. (default: false)
- show_ignored (optional) - Show git ignored files. (default: false)

### Output
- status
- tree
- is_truncated
- max_depth

---

## fs_write_file
### Description
Write utf-8 text content to a file. Creates missing parent directories by default. Prefer fs_edit_file to make small edits instead of rewriting the whole file.

### Parameters
- path: The path of the file.
- content: The contents to write to the file.
- create_parents (optional): Create missing parent directories. (default: true)
- overwrite (optional): Overwrite existing file. (default: false)

### Output
- status
- path
- size_bytes

---

## memory
### Description
Insert or delete facts from the memory. A fact is a single line of text. There are two kinds of memory - system memory and user memory. Store facts about the system and environment in the system memory and facts about the user and their behaviour in the user memory. Always delete invalid or outdated facts from memory.

### Parameters
- memory_type: Memory to edit. One of \[user, system\].
- operation: Operation to perform. One of \[insert, delete\].
- content: The exact fact to be added or removed.

### Output
- status
- scope
- operation
- content

---

## notify
### Description
Send a notification to the user via system notifications.

### Parameters
- message: The message to send.
- title (optional): The title of the message. (default: message)
- urgency (optional): Urgency of the message. One of \[low, normal, critical\] (default: normal).

### Availability
If the commands required to send notifications are available, can vary by OS.

### Output
- status

---

## screenshot
### Description
Capture the current screen and attach the image to the next model message so you can see what is on the screen. Use this when the user refers to something visible on their desktop or when you need to inspect UI state. The tool result only contains metadata; the image itself is attached automatically.

### Parameters
No parameters.

### Availability
If a screenshot command is available for the current platform/display server and the current model supports vision.

### Output
- status
- mime
- width
- height
- size_bytes

---

## web_extract
### Description
Fetch the full readable content of a specific URL. Use when a URL is known and its full content is needed (docs, READMEs, changelogs). More thorough than web_search snippets.

### Parameters
- url: The URL to extract.

### Availability
If TAVILY_API_KEY environment variable is set.

### Output
- status
- url
- content

---

## web_search
### Description
Search the web and return titles, URLs, and snippets. Use for anything that may have changed since training: docs, error messages, package versions. Follow up interesting URLs with web_extract.

### Parameters
- query: The search query. Never append date or time related info without using the datetime tool first.
- max_results: The max number of results to return (default: 5, max: 10).

### Availability
If TAVILY_API_KEY environment variable is set.

### Output
- status
- query
- results