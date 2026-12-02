# DCP Profile Library (`dcp_import`)

`rawpicker` reads `.dcp` camera profiles exclusively from its own profile library directory and does not scan Adobe CameraRaw folders at runtime.

## Library Root & Environment Variable

The library root resolves in this order:

1. `RAWPICKER_PROFILES` environment variable, if set and non-empty.
2. Windows default: `E:\rawpicker\profiles`
3. WSL / Unix default: `/mnt/e/rawpicker/profiles`

## Directory Layout

```text
<root>/
  index.tsv
  <Vendor>/
    <Model>/
      <original file name>.dcp
```

- `<Vendor>` and `<Model>` are derived from each `.dcp` file's `UniqueCameraModel` tag (`0xC614`), sanitized for filesystem paths.
- `index.tsv` starts with a `#` header comment line followed by sorted `<UniqueCameraModel>\t<Vendor>/<Model>` entries.

## Importing Adobe CameraRaw Profiles

Run `dcp_import` once to populate or update the library:

```bash
cargo run --release --bin dcp_import -- [--adobe <dir>] [--out <dir>] [--dry-run]
```

- `--adobe <dir>`: Adobe CameraProfiles root (defaults to `C:\ProgramData\Adobe\CameraRaw\CameraProfiles` on Windows, `/mnt/c/ProgramData/Adobe/CameraRaw/CameraProfiles` on WSL/Unix).
- `--out <dir>`: Destination library root (defaults to `dcp_library_root()`).
- `--dry-run`: Scans and prints the summary without writing files or `index.tsv`.

Existing identical destination files are skipped (`unchanged`). Conflicting files with different bytes are never overwritten (`conflicts`). Re-running rebuilds `index.tsv` idempotently from all `.dcp` files in the library.
