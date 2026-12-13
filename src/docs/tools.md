# Tool Structure

- All tools use nerdfont icons for their icons.
- All tool responses must contain a "status" key.
- Outputs are never split into stdout and stderr so that the order of the output is preserved.
- All information about what a tool did is returned to the agent, including all info about how a tool failed in case of failure.

## Common functions
Common functions shared by all tools. This includes:
- expand_tilde: expand any ~ in paths
- run_cmd: run commands required by any tool. Has the option to stream the output (stdout+stderr) to the user using agent events. Takes in cancellation token to cancel execution if agent gets stopped. Takes in a timeout option that limits the maximum time that the command can take to execute. Takes in a cwd option to set the current working directory. Returns the full output of the command (stdout+stderr mixed not separate) and the exitcode if not timed out.

# Tools
## datetime
### Description
Get the current exact time in rfc2822 format. Use this tool whenever exact time is required. The time mentioned in the system prompt might be very out of date so don't rely on it for precise work.

## doc_convert
### Description
Convert one document format to another. Uses pandoc under the hood. To create new documents use the doc_create tool instead.

### Parameters
- input_path: The path of the file to convert.
- output_path: The output path of the converted file.
- from_format: Override input format detection.
- to_format (optional): Override output format.
- extra_args (optional): Extra flags that can be supplied to pandoc from the allowlist \[--standalone, --toc, --number-sections, --self-contained\].

### Availability
If pandoc is available.

---

## doc_create
Create a document (pdf, docx, odt, html, ...) using markup (markdown, latex, typst). To convert existing documents use the doc_convert tool instead.

### Parameters
- input_format: Source format, one of \[markdown, latex, typst\].
- content: The markup contents.
- output_file: Path of the output file.

### Availability
If pandoc, pdflatex and typst are available.

---

## exec_python
### Description
Execute python 3 code to get the output and exit code. Runs in a fresh interpreter, no persistent state. Use for scripting, math and any deterministic processing.

### Parameters
- code: The code to execute.
- working_dir (optional): The working directory to execute the code in (default: .).
- timeout_secs (optional): Timeout in seconds. (default:30)

### Availability
If the python command is available (command might vary on windows and linux)

---

## exec_shell
### Description
Execute a shell command (bash on linux, powershell on windows) to get the output and exit code. Use this to run cli tools. Optionally supports running in a nix shell to access external packages or development tools. Use a nix shell if tools that are not installed are required.

### Parameters
- command: The command to run.
- working_dir (optional): The working directory for the command (default: .).
- timeout_secs (optional): Timeout in seconds. (default:30)
- use_nix_shell (optional): Whether to run in a nix shell. (default: false)
- nix_shell_path (optional): Path to the nix shell (default: current dir's flake)

--- 

## fs_edit_file
### Description
Edit utf-8 files by specifing the old text and new text. All matched instanced of old text will be replaced. Can do batch edits. If even one edit in a batch does not match then the whole edit fails. Prefer this over rewriting files for small changes.

### Parameters
- path: Path of the file to edit.
- edits:
  - old_text: Unique text to replace.
  - new_text: Replacement text.

---

## fs_file_ops
### Description
Single file operations: move/rename, copy, delete. Move and copy creates missing parent directories. Deleting symlinks only deletes the symlink not its target.

### Parameters
- operation: Operation to perform. One of \[move, copy, delete\].
- source: The source file.
- destination: The destination file.
- overwrite (optional): Whether to overwrite existing files. (default: false)

---

## fs_list_dir
### Description
List the contents of a directory. Will return the filename, filetype, permissions, size, owner, group, and modification time.

### Parameters
- path (optional): The path of the directory to list (default: .).

---

## fs_read_file
### Description
Read any text or document like file. Text files (txt, rtf, csv, source code files etc) are read as is. Document files (pdf, docx, odt, pptx etc) are automatically converted to text first before reading using xberg. Returns a maximum of 100000 characters per read, the offset can be used to read larger files. If a file was converted before reading or if it was truncated it will be indicated in the response.

### Parameters
- path: Path of the file to read.
- offset (optional): The character offset to start reading from. (default: 0)
- max_chars (optional): Number of characters to read. (default: 10000, max: 100000)

---

## fs_search_dirs
### Description
Find files and directories by name or pattern. Uses regex pattern by default, can use glob. Respects .gitignore and skips hidden files by default. Use when part or full filename is known but not it's location.

### Parameters
- pattern: The pattern to search for.
- path (optional): The path to search in. (default: .)
- max_depth (optional): Recursion limit. (default: 10)
- use_glob (optional): Treat pattern as glob instead of regex. (default: false)
- raw_string (optional): Treat the pattern as raw string not glob or regex. (default: false) 
- case_sensitive (optional): Use case sensitive matching. (default: false)
- type (optional): Search for only file, dir or symlink.
- extension (optional): The extension of the fils (eg: rs).
- hidden (optional): Include hidden files. (default: false)
- no_ignore (optional): Don't respect the .gitignore file.

---

### fs_search_files
### Description
Search file contents recursively. Respects .gitignore and skips hidden files by default. Uses regex by default. Use to find a string, function, symbol or pattern in one or across several files.

### Parameters
- pattern: The pattern to search for.
- path: The 