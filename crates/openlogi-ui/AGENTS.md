# openlogi-ui — presentation shared by the GPUI processes

Action icons, colors, the GPUI asset source, and the locale catalogs. The desktop app
and the overlay both link this crate, and the agent links it without the `gpui`
feature: evaluate each new dependency against all three. What only the settings app
draws stays in `openlogi-desktop`. Read the
[GUI rules](../openlogi-desktop/AGENTS.md#gui-rules) before you change a GPUI file.

## i18n (rust-i18n + Crowdin)

- **`locales/en.toml` is the English source of truth.** Call sites use stable
  product-domain semantic keys such as `device.connected`, while each locale
  stores its text under the matching domain table. When adding a message, add
  the **same key to every** `locales/<code>.toml` in the same change, at the
  **same position** —
  the parity test enforces both order and key set so catalogs stay diff-aligned.
  Changing English copy does not rename the key.
- Values for non-English locales may be a best-effort translation (or temporarily
  match English when no better string is ready). Crowdin improves them later;
  do not leave keys missing — the parity test fails the build.
- An English fill-in value stays untranslated in Crowdin: translation upload
  runs with `import_eq_suggestions` off (also the
  [CLI](https://crowdin.github.io/crowdin-cli/commands/crowdin-upload-translations)
  and API default), which skips any value equal to its source string, so never
  turn that option on.
- TOML is parsed at **compile time** — a syntax error fails the entire GUI
  build. Catalog values are TOML basic strings grouped under stable
  product-domain tables.
- The locale key test (`openlogi-ui/tests/catalog_parity.rs`,
  `locale_files_have_the_same_keys`) requires every non-English file to carry
  **exactly** the keys in `en.toml` (no lag, no extras), in the same order and
  with the same interpolation placeholders.
- Adding a locale: drop the `.toml` in `crates/openlogi-ui/locales/` and add the
  `SUPPORTED` entry in `openlogi-core`'s `locale.rs` (picker order: native-name
  alphabetical per script). The parity test's `include_str!` list must grow too —
  it asserts its own coverage against `SUPPORTED`, so forgetting fails the build
  rather than silently leaving a catalog unchecked.
- Check with `cargo test -p openlogi-ui locale` (catalog parity, runs everywhere)
  and `cargo test -p openlogi-desktop i18n` (end-to-end key resolution; CI's Linux
  tests exclude the app crate, so that one runs on macOS CI and locally, and needs
  the Xcode/Metal env from devenv). The overlay and agent each resolve one semantic
  key in their `the_shared_catalog_is_wired_up` test, so a broken relative
  `i18n!` path fails loudly instead of silently serving English.
- Crowdin workflow (`.config/crowdin.yml` + `.github/workflows/crowdin.yml`):
  1. Snapshot complete `locales/*.toml`, and write the per-locale count of values
     equal to English to the job summary (`english_fill_in_report.py`; never fails)
  2. Upload `en.toml` sources + per-language translations from git
  3. Download with `skip_untranslated_strings` (sparse export is OK)
  4. **Merge** via `.github/scripts/i18n/merge_crowdin_download.py` — only apply values
     that differ from English; never delete keys; never keep English fill-in
  5. Open `crowdin/i18n` only when a real value improved
