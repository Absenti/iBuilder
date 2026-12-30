# Localization

The app speaks English (development language), French, Spanish, German, Italian, Brazilian Portuguese, Japanese, Korean and Simplified Chinese. A device language the app does not list gets
**English** (`CFBundleDevelopmentRegion = en`; any Portuguese gets `pt-BR`).

* **One file per language**: `ios-app/HyperCore/Localization/{en,fr,es,de,it,pt-BR,ja,ko,zh-Hans}.lproj/{Localizable,AppShortcuts,InfoPlist}.strings`
  (classic `.strings`, no `.xcstrings` catalog).
* **The keys are the French source strings, unchanged.** `fr.lproj` maps every key to itself and is generated; never edit it.
  `en`, `es`, `de`, `it`, `pt-BR`, `ja`, `ko`, `zh-Hans` are translated from `Localization/keys.tsv`. A key missing from a language shows its French key.
* The language follows iOS (Settings > iBuilderNX > Language) unless the app's own Réglages › « Langue » menu picks one: it writes the app's
  `AppleLanguages` (plus `AppLanguageChoice`), « Système » removes both; `Bundle.main` reads it at launch, so the change shows after a relaunch
  (`AppLanguageLogic`). Each game's language is a separate row of its settings (`DM_LANG`, `GameLanguageLogic`).

## Adding a language

1. `Localization/<code>.lproj/` with the three `.strings` files (translated from `keys.tsv`; the project picks the folder up at the next
   `xcodegen generate`, which `scripts/package-ipa.sh` runs: no hand edit of the Xcode project).
2. `<code>` in `CFBundleLocalizations` (`Support/Info.plist`), in `AppLanguageLogic.codes` (the « Langue » menu) and in `LANGS` (`scripts/l10n.py`).
3. `scripts/check-l10n.sh` must pass.

Not covered by these files: messages written by the Rust core (build, import, export, NAS errors and progress lines) stay in French whatever
the app language.

The name of a built game is its own title in the player's language, read in its `control.nacp` (`hc_core::nacp`: the plain table, and the compressed one of newer games). The languages asked
for are iOS's list (`Locale.preferredLanguages`, which starts with the language chosen for the app), then the app's: a Traditional Chinese or Polish title shows although the app has no such
translation. A build writes it (`title_langs` in `gameapp.config`), and the app looks at each game once per launch (`ibuilder_refresh_game_name`). `Documents/games/<id>/name.auto` says which name
the app wrote, then the game's other titles, by which a file known by its name only, the search and the paused builds still find it. A `name.txt` that differs from it was chosen by somebody
and stays. A game of a source that is not built yet keeps the name of its file.

## Words kept in English

The player's own words win over a dictionary's. In French (the source) and Spanish, the technical terms players and the scene use in English stay in
English: **shader**, **build** (« le build », « el build »), **log/logs** (not « journal », « registro »), **pipeline**, **frame generation** / FrameGen,
**upscaler**, **MetalFX**, **buffer**, **stutter** (« anti-stutter »), **mod**, **DLC**, **cache**, **GPU/CPU**, **fps**, **AIR**, **Metal**, **NAS**, **RAM**.
Ordinary words keep their translation (« images par seconde », « saccades », « parche », « caché » and « compilar » as a verb in Spanish are fine).
Simplified Chinese follows the usual Chinese UI terms.

## The two commands

```
scripts/l10n-extract.sh            # compile (simulator SDK), read the compiler's .stringsdata, write keys.tsv, regenerate fr.lproj
scripts/l10n-extract.sh --no-build # same, from the last build (build/DerivedData-l10n or the one package-ipa.sh simulator left)
scripts/check-l10n.sh              # every language of l10n.py LANGS (+ fr): missing / extra / format specifiers / syntax. Exit 1 on any. Fast, no build.
scripts/check-l10n.sh -v           # every problem instead of the first 8 per category
```

Run extract after you change strings, then check. `keys.tsv` columns: `table key source specifiers kind locations`
(documented at the top of `scripts/l10n.py`; keys are TSV-escaped). `kind = neutral` means nothing to translate (`%@ · %@`, `%lld`,
`100 %`): not required in the language files. Tables: `Localizable` (everything), `AppShortcuts` (Siri phrases), `InfoPlist`
(`Support/Info.plist` usage descriptions, key = Info.plist key).
`xcodebuild -exportLocalizations` is not used: it builds for the device SDK and the link fails with the per-SDK Rust/C libraries.

Build the app with `IBUILDER_ENGINE_NEXT=0 scripts/package-ipa.sh simulator` when `dist/host-next` is not built (the default is the next engine).
A fresh worktree has no `build/`, `dist/`, `target/dist/ios` or `scripts/local.env`: copy them from the main checkout (they are ignored files).

## What is already localized (write nothing special)

SwiftUI turns a **string literal** into a key where the parameter type is `LocalizedStringKey`:
`Text("…")`, `Button("…")`, `Label("…", systemImage:)`, `Toggle("…")`, `.alert("…")`, `.confirmationDialog("…")`, `.navigationTitle("…")`,
`Section("…")`, `CommandMenu("…")`, `.accessibilityLabel("…")`, `.help("…")`, `TextField("…", text:)` (the placeholder), `Picker("…")`,
`ShareLink`/`Menu` titles. Interpolations are keys too: `Text("Supprimer \(name) ?")` is the key `Supprimer %@ ?`.
App Intents: `LocalizedStringResource` titles/descriptions and `IntentDialog` literals are extracted as they are. Siri phrases go to `AppShortcuts.strings`.

Do nothing for these. Do **not** rewrite them.

## What you convert

| situation | before | after |
|---|---|---|
| an on-screen `String` built in code | `return "Aucun jeu"` | `return String(localized: "Aucun jeu")` |
| with interpolation | `"\(n) fichiers"` | `String(localized: "\(n) fichiers")` (key `%lld fichiers`) |
| ternary of strings | `ok ? "oui" : "non"` | `ok ? String(localized: "oui") : String(localized: "non")` (or keep a literal if the target is a `LocalizedStringKey`) |
| string stored in `@State`/model, shown later | `message = "Copie faite."` | `message = String(localized: "Copie faite.")` and `Text(message)` (a `String` in `Text` is verbatim: right, it is already localized) |
| a `String` property shown with `Text(x)` | `Text(label)` where `label: String` literal-fed | make `label` a `LocalizedStringKey`, or build it with `String(localized:)` where it is made |
| a dictionary / table of labels | `["auto": "Auto"][v]` | a `switch` returning `String(localized:)` |
| text glued around a value | `"Ajouté : " + list + ". Reconstruis…"` | one key with the value inside: `String(localized: "Ajouté : \(list). Reconstruis…")` |

Rules for keys:

* **One whole sentence per key, punctuation included** (« . » is `。` in Chinese). Never build a sentence from fragments, never `+` pieces.
* **Never** use `String(format:)` on a French literal for on-screen text; use `String(localized: "… \(x) …")` (the toolchain writes `%@`, `%lld`).
* Numbers interpolated as `Int` become `%lld`; `String` become `%@`; `Double` need `String(format:)` for the digits, then interpolate the result.
* A literal `%` in a key is written `%%` by the compiler; translators keep `%%`.
* **Plurals: two keys**, picked by the code (`.strings` is used, not `.stringsdict`; `^[…](inflect: true)` does NOT work with `String(localized:)`, it
  returns the raw markup). `n == 1 ? String(localized: "1 jeu") : String(localized: "\(n) jeux")`. Suffix tricks (`"\(n) clé\(n > 1 ? "s" : "")"`,
  `"fin\(s)"`) are **bugs for translation**: replace with two keys. Keep a dedicated zero string if the code has one (`"aucune copie"`).
  Chinese translators use the same text in both keys.
* Reordering for another language is allowed with positional specifiers: `%2$@ … %1$lld` (the checker compares position and type).

## Shared components (App/Theme.swift, App/RootView.swift, Library/GameSettingsCard.swift, Engine/LogPane.swift)

Same rule as SwiftUI's own `Text`: **a literal is a key, a `String` variable is shown verbatim** (data, or text already localized).

`StatusPill`, `CoverPill`, `CapsuleButton`, `SectionLabel`, `ListRow`, `SectionHeader`, `InfoRow`, `LogPane` store `Text` and have three kinds of `init`:
`Text` (always works), `LocalizedStringKey` (literals), generic `StringProtocol` (verbatim, `@_disfavoredOverload`). `RoundIconButton(label:)`,
`Segmented(label:caption:options:)` take `LocalizedStringKey` (options: `[(storedValue, LocalizedStringKey)]`: the stored value never changes).

```swift
ListRow(title: "Journaux", value: "10 dernières minutes, un zip", symbol: "doc.text")   // literals: keys, unchanged call site
ListRow(title: "Fichier du jeu", value: byteText(size), chevron: false)                  // literal title, String value: verbatim value
ListRow(title: "Libre", value: String(localized: "\(n) jeux"))                            // already localized String: verbatim
ListRow(title: Text(verbatim: file.lastPathComponent), value: Text("\(n) DLC"))           // a dynamic title or a mix: use the Text init
InfoRow(label: "Version", value: Engine.version, mono: true)                              // value verbatim (a technical value)
InfoRow(label: Text(verbatim: item.name), value: sizeText)                                // data label + String value
SectionLabel(title: "Tous les jeux", trailing: String(items.count))                       // NOT "\(items.count)": that makes a key `%lld`
LogPane(title: Text(verbatim: "gameapp.chain.log"), source: .file("gameapp.chain.log"))  // file names are not keys
```

Limits of the overloads (they are why the `Text` init exists): at most ONE of two params can be a `String` variable with a literal in the other
(`ListRow(title: s, value: s)` does not compile: wrap with `Text(verbatim:)`). A ternary mixing a literal and a `String` (`c ? "lit" : s`) is a `String`:
the literal is NOT localized; write `c ? String(localized: "lit") : s`. A technical literal that must not be a key (`"0x\(hex)"`, `"seedds/nxnative"`,
`"ABI"`, `"✓"`) goes through `Text(verbatim: …)`.

Folder-private helpers with text parameters (`Pill`, `Banner`, `ToolsSheet`, `section(_:rows:)`, `tile(_:_:)`…) follow the same rule: make the
parameter `LocalizedStringKey` (literal call sites unchanged) or `Text`, never a bare `String` that a literal feeds.

`Text(x)` with `x: String` is verbatim: that is the **only** reason `Text(item.name)` is right. Never wrap data in `String(localized:)`.

`RootView.Tab` keeps `rawValue` = "Bibliothèque"/"Build"/"Réglages" as its **identity** (the `-startTab` argument, `tab-bibliothèque` ids, `shelf.requestedTab`);
what is displayed is `tab.title` (a `LocalizedStringKey`). Same idea for any enum used as an id: add a `title`, keep the `rawValue`.

## NEVER localize

* identifiers, `accessibilityIdentifier`, SF Symbol names, asset names, notification names;
* `settings.tsv` keys and values (`"auto"`, `"handheld"`, `"fill"`, `DM_*`), environment variable names, `Documents/env.txt` content, UserDefaults keys;
* file and folder names (`gameapp.chain.log`, `Exports`, `Saves`, `.diag`), game names, paths, title ids, extensions;
* any string the code compares, parses, splits or searches: log filters (`[RED]`, `[ROUGE]`, `fail`, `refused`), `contains("present #1")`,
  `hasPrefix`, regex patterns, `-simulateCompat` values, `requestedTab` values;
* anything passed to the Rust core or written to a log/diagnostic the core or a tool parses. **Log and diagnostic lines (`RunJournal.app`,
  `NSLog`, `Documents/.diag/*`, `DeviceCompat.reportText`, `GameAudioSession.lastLine`) stay French**: they are read by developers and parsed;
* text coming from the Rust core (stage names, error lines, summaries): shown as the core wrote it. Only the app's own wrapper text around it
  is localized: `String(localized: "Échec : \(coreMessage)")`;
* debug-only strings behind a launch argument (`-debugPlayer`, `-bootOverlayDemo`).

`NSLog`/`print` arguments and `UserDefaults` keys are not on screen: leave them.

## Where text is NOT reached by SwiftUI

* `UIAlertController`, `UIActivityViewController` titles, `UIDocumentPicker` prompts, UIKit labels: `String(localized:)`.
* Notifications (`UNMutableNotificationContent.title/body`) and background-task descriptions: `String(localized:)` at the moment of creation.
* `Date`/`ByteCountFormatter`/`NumberFormatter` follow `Locale.current` (the app language): do not hardcode « Go », « Mo »; do not hardcode decimal commas.
* Info.plist user-facing strings live in `InfoPlist.strings` (`NS…UsageDescription`); add the new key to `Support/Info.plist` and rerun extract.
* New Siri phrases: `AppShortcuts.strings` (the extract picks them up from the `AppShortcutsProvider`).

## Workflow for a folder

1. Convert the Swift files of your folder to the conventions above (compile with `scripts/package-ipa.sh simulator`).
2. `scripts/l10n-extract.sh` and look at your keys in `keys.tsv` (`grep` your folder): a key that is a file name, a hex value, `%@`-only text or a
   technical literal means a `Text(verbatim:)` is missing; `…%@ clé%@` means a plural by suffix.
3. Do not edit `en/es/zh-Hans` (phase 3). `scripts/check-l10n.sh` is expected to report missing translations until then; it must report no
   `format`/`syntax`/`extra` problems for the files that have entries, and `fr` must be OK.
