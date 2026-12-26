# m1-project

A CLI that makes **structured, validated edits** to a MoTeC M1
`Project.m1prj` — create channels, parameters, tables, groups and scripts,
change a component's permissions / unit / type / storage class, set a script's execution rate
— **from the editor** instead of hand-editing a large XML file and guessing
the conventions.

It is the write-side companion to the read-only
[m1-lsp](https://github.com/C-Nucifora/m1-lsp) language server: the LSP keeps
serving reads (hover, go-to-def, diagnostics), and `m1-project` owns the
mutations. The [m1-vscode](https://github.com/nedlane/m1-vscode) extension and
the [nvim-m1](https://github.com/C-Nucifora/nvim-m1) plugin both invoke this
binary, so the same edits are available in either editor.

## Why a separate tool

The `.m1prj` is a large XML file that **MoTeC M1-Build also writes**. To stay
out of its way, every edit here is **surgical**: the target element is located
byte-accurately and the smallest possible text change is spliced in, leaving
the rest of the file — formatting, comments, attribute order — untouched. And
every edit writes **exactly the shape M1-Build itself writes** (the same
element bodies, number formats, and view-tree bookkeeping), so a project
edited here looks to M1-Build like one it edited itself.

Edits are validated (valid security levels, known types, no duplicate names,
the target clock exists), so an invalid project can't be produced.

## Install

Prebuilt binaries for Linux, macOS, and Windows are attached to each
[release](https://github.com/nedlane/m1-project/releases) — the editor
integrations fetch them automatically. Or build from source:

```sh
cargo install --git https://github.com/nedlane/m1-project.git --tag <latest>
```

## Usage

```sh
m1-project create-channel --project Project.m1prj --name "Root.Driver.Throttle" --type f32 --unit %
m1-project set-call-rate  --project Project.m1prj --script "Root.Engine.Control" --rate 100
m1-project set-storage-class --project Project.m1prj --component "Root.Control.Menu" --storage-class flash
m1-project rename-component --project Project.m1prj --name "Root.Old" --new-name "New"
m1-project diff           --base old/Project.m1prj --project Project.m1prj
m1-project validate       --project Project.m1prj          # read-only structural check
m1-project validate       --project Project.m1prj --modules-dir "/path/to/M1/Build/Modules"
m1-project validate       --project Project.m1prj --max-format 10108  # fail if a newer M1-Build migrated it
m1-project format         --project Project.m1prj          # report the file-format version
m1-project format         --project Project.m1prj --target 10108      # convert (downgrade) the file format
m1-project list-components --project Project.m1prj --json  # machine-readable inventory
```

Run `m1-project --help` for the full list of commands and flags.

- **`create-*`** — channels, parameters, constants, tables, references,
  groups, and (scheduled) functions, including the backing `.m1scr` where
  M1-Build would create one.
- **`set-*` / `add-tag` / `remove-tag`** — the M1-Build *Properties* rows:
  security, type, channel storage class, a constant's literal value, unit, physical quantity,
  validation bounds, display format, tags, comments, and script call rate.
- **`delete-component` / `rename-component`** — structure edits with the
  bookkeeping M1-Build does (rename rewrites triggers that resolve into the
  subtree and renames the backing `.m1scr` on disk; delete refuses to orphan
  referencing scripts unless `--force`).
- **`format`** — report or convert the project's **file-format version**.
  M1-Build silently upgrades a project's format on open (e.g. `10108` → `10109`
  going from M1-Build 1.4.4 to 1.4.5), with no prompt and no supported way back,
  and a newer format then locks out every machine on an older build. `format`
  (no `--target`) reports the current `FileFormat`, the M1-Build that wrote it,
  and the known format↔writer mappings; `format --target <N>` performs a
  **byte-exact, reversible** conversion (only `10108 ↔ 10109` is supported).
  Downgrade is the case that matters — it unblocks a teammate on an older
  M1-Build without everyone upgrading in lockstep. Pair it with
  `validate --max-format <N>` to **fail CI** when a project's format exceeds
  the version the team has standardised on, so an accidental bump is caught in
  the PR instead of on someone's bench.
- [`diff`](#compare-projects-and-calibrations) compares project properties
  and optional calibration values by M1 path.
- **`validate` / `list-components` / `list-rates` / `list-security`** —
  read-only queries. `validate` mirrors M1-Build's own structural findings
  (referencing its error numbers), so CI can catch what M1-Build would flag
  before the project ever opens there. With `--json`, each finding carries a
  `code` field — the matching M1-Build error number (`1601`, `1338`, `1024`,
  `1132`, …) where one is known, or `null` for checks with no documented code — so a
  CI consumer can triage or suppress by error number without parsing the
  free-text `message`. File-aware DBC checks locate each `.m1dbc` through the
  governing workspace rather than assuming a hard-coded `dbc/` directory. A
  project-local source wins; otherwise the module name and imported MD5 must
  identify one file unambiguously. Module-inherited tag checks load the
  project's exact selected `.m1mod` versions from `--modules-dir`,
  `M1_MODULES_PATH`, or the standard Windows/WSL M1-Build installation. If
  module files are unavailable, project-local checks still run and a warning
  identifies the missing metadata and incomplete inherited checks. Warnings
  preserve exit status 0; library export ownership validation remains limited
  even when metadata is supplied. Tag checks follow M1-Build's object kinds:
  Normal, Diagnostic, Advanced and Pin belong on channels, while Setup and
  Tune belong on parameters and assigned IO resources (warning `1140`); IO
  characteristics, IO methods and unassigned resources are not judged. A
  tag conflict (`1141`) replaces the other tag findings for that object. A
  State channel, or a State group's default value, that carries a Type tag
  other than Normal gets warning `1647`; an untagged one only lacks its
  mandatory Type tag. An assigned IO resource with Setup needs Input or
  Output (`1648`). A group containing an object named `Sensor` needs a
  Normal-tagged default value (`1649`), following object and module-class
  defaults. `--check-mandatory-tags` reports `1142` for plain channels,
  parameters and tables with no Type tag of their own or from an ancestor,
  and for untagged assigned IO resources. `list-rates` and `list-security` expose the
  project's valid call-rate clocks and security groups (both project-specific —
  a project may declare custom security groups inline) so an editor can offer a
  picker that always matches what `set-call-rate` / `set-security` will accept.

Library consumers can use `selected_module_xmls` to share the CLI's exact-version
module discovery and coverage findings, then pass the loaded XML to
`validate_with_modules`. Missing, unreadable, malformed or mismatched module
definitions are skipped with warnings; malformed project XML remains an error.
An unavailable selected version never falls back to another installed version.

Flash-backed channels persist only when reachable project code calls
`System.Preserve()`. Keep that call at 1 Hz or slower. `m1-typecheck` reports
flash-backed projects that have no reachable preserve call.

For editing commands, `--dry-run` previews a unified diff and lists side
effects such as script renames. Use `--stdout` to print the resulting XML
for piping. Both flags leave files untouched. Without either flag, editing
commands update the project atomically. Read-only queries never write files.

## Compare projects and calibrations

Use `diff` to review two revisions without opening or writing either project
in M1 Build. Pass both calibration files to include parameter values, table
breakpoints and body cells. To compare calibrations alone, pass the same
project file to both project flags.

```sh
m1-project diff --base old/Project.m1prj --project new/Project.m1prj \
  --base-calibration old/parameters.m1cfg --calibration new/parameters.m1cfg
```

A change to a single table cell and a change in access level look like this.

```text
changed calibration "Root.Demo.Map" "Body.Value"[1,0,0]  "30" -> "32"
changed component "Root.Demo.Gain" "Props.Security"  "Tune" -> "Calibration"
2 fields changed
```

Add `--json` for an array sorted by `section`, `path`, `field` and `site`.
Each record has a `change` of `added`, `removed` or `changed`. The `before`
and `after` values are strings, with `null` for a missing field. Each
`site` is a zero-based `[x,y,z]` or `null` outside a table cell. Renames
appear as removals and additions. Both reports can contain proprietary
names and values. Keep them in a private checkout or job.

Exit status is **0** for equal fields, **1** for differences and **2** for
invalid arguments, I/O errors or ambiguous input. The command checks all
inputs before printing any results and sends errors to stderr.

The comparison covers the following fields.

- `project` includes the project name, M1 Build version, file format, target
  hardware and package version.
- `component` includes component and `Props` attributes such as the script
  filename, selected trigger, security and validation bounds. It also checks
  default display settings, user tags, axis definitions and the ordered
  parameter and return slots in function signatures. A legacy `ReturnType`
  maps to the first return slot. The diff combines legacy `SelectedTags`
  and `List.UserTags` into one case-insensitive set. An explicit empty set
  still overrides inherited tags. Components outside the flat component
  list and the organisation tree cause an error.
- `calibration` includes cell values, types and units. Both `Demo.Gain` and
  `Root.Demo.Gain` normally resolve to `Root.Demo.Gain`. If both names
  occur in the project, an unqualified calibration entry is ambiguous.
  Entries with no matching project component remain visible. A table
  uses explicit `Site` coordinates. When a whole block omits coordinates,
  the X index advances fastest, followed by Y and Z. Duplicate paths,
  mixed addressing within a block, empty table cells and inconsistent table
  shapes are errors. Empty parameter values from `m1-cfg-export` remain
  distinct from missing parameters.

The comparison ignores XML formatting, component order and the organisation
tree. It compares floating-point and fixed-point decimal spellings exactly,
so `2.50` and `2.5e0` match without rounding. Other cell values compare as
trimmed text. It skips comments, type and module declarations, and script
contents. Run `validate` separately for structural checks. Rust callers can
use `diff_projects` with decoded project and configuration XML.

## Development

The CI gate is `cargo test`, `cargo clippy --all-targets -- -D warnings`, and
`cargo fmt --all -- --check`. Corpus tests run against a real project checkout
when one is present as a sibling, and skip otherwise. Checks that need
cross-script dataflow or a unit-dimension model deliberately live in
[m1-typecheck](https://github.com/C-Nucifora/m1-typecheck), not here.

## License

GPL-3.0-or-later — see [LICENSE](LICENSE).

## Trademark

Independent, community-built open-source tooling for the MoTeC® M1 script
language. Not affiliated with, authorised, or endorsed by MoTeC Pty Ltd.
"MoTeC" and "M1" are trademarks of MoTeC Pty Ltd.
