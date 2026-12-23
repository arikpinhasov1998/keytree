# KeyTree

Find files by keyword on a (network) drive, see where they are as a **tree**, and export the list of paths.

- Give it any number of keywords; match **any** of them (default) or **all** of them (`--all`).
- Matches file **names** (case-insensitive), not file contents.
- Reads many folders in parallel, which makes it fast on network drives.
- One standalone `KeyTree.exe`, nothing to install.

```
Z:\
├── Finance\
│   └── 2024\
│       ├── budget_2024.xlsx   <-- [budget]
│       └── Invoice_Jan.pdf   <-- [invoice]
└── HR\
    └── Contracts\
        └── contract_john.docx   <-- [contract]
```

## Download

Get `KeyTree.exe` from the [latest release](../../releases/latest).

Windows may show a "Windows protected your PC" warning the first time, because the exe isn't code-signed. Click **More info → Run anyway**.

## Usage

**Double-click `KeyTree.exe`**: it asks for the folder, the keywords and any/all, then opens the results folder.

**From Command Prompt / PowerShell:**

```bat
KeyTree.exe "Z:\" invoice budget 2024
KeyTree.exe "\\server\share\Projects" report final --all
KeyTree.exe "Z:\" contract --ext pdf docx --out C:\Temp\results
```

| Option | Meaning |
|---|---|
| `--all` | file name must contain **all** keywords (default: any) |
| `--include-dirs` | also match folder names |
| `--ext pdf docx` | only these file types |
| `--out <folder>` | where to save results (default: `KeyTree results\<date-time>`) |
| `--no-tree` | don't print the tree on screen |
| `--threads <n>` | folders read at the same time (default 32) |

## Output files

| File | Contents |
|---|---|
| `matches.txt` | one full path per line |
| `matches.csv` | path, name, type, matched keywords, size, last modified (opens in Excel) |
| `tree.txt` | the tree view |

Folders that can't be read (no permission, offline) are skipped and listed at the end.

## Build from source

```bash
cargo build --release   # -> target/release/keytree(.exe)
```

Every push is built and tested on Windows and Linux by GitHub Actions. Pushing a tag like `v1.0.1` publishes a release with `KeyTree.exe`.
