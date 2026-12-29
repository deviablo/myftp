# Contributing

Thank you for helping. Bug reports, translations and pull requests are welcome. Please write them in English.

## Reporting a bug

Say which distribution and desktop you use, which type of connection, what you did and what happened. If you know which program the server runs, name it. **Never post your password**, and remove the address of your server and private file names.

Found a security hole? Please do not open a public issue. Use “Report a vulnerability” under “Security” on GitHub.

## Changing code

1. Install the tools as described in the [README](README.md#building).
2. Read [docs/architecture.md](docs/architecture.md). It explains the rules that keep files and passwords safe.
3. Try your change with `--demo`, or with the servers of `core/tests/servers.rs`, never on a server that matters.
4. Run the same checks as the build server:

```sh
tools/test.sh
cargo clippy --all-targets --locked -- -D warnings
```

Changes to `core` need a test: **this app must not lose files.** Do not run the tests as root, some of them rely on missing permissions. The tests start their own servers.

## Texts and translations

The English text in the source code is the key; `app/languages/xx.json` holds the other languages. In code, write `t("Plain text")` or `f("{0} files", &[&n])`.

- **New or changed text:** update it in every language file. A test lists what is missing or no longer used.
- **Better translation:** change only the value on the right. Keep placeholders such as `{0}` or `{0:N0}`, and leading commas and spaces.
- **New language:** add a JSON file with all keys, then add it to `FILES` in `app/src/l10n.rs`, to the `--lang` help in `app/src/main.rs` and the man page, and to the launcher and metainfo files in `data`.

The name “My FTP” is not translated.

## Style

Follow the code around you. Comments are in English and say why, not what. The code is not formatted with `rustfmt`, so please do not reformat files.
