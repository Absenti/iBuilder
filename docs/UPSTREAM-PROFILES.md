# Upstream game profiles: a game the app does not bundle, profiled by the engine's repository

## What it does

The profile stage (stage 1) renders a **registered** game from the `dm/games/<title ID>/game.tsv` the app bundles, and
derives a **provisional** `game.tsv` for any other game from the extraction (a guess: no tuned memory reservation, no frame
rate, no upload switches). The engine this app drives, [`seedds/nxnative`](https://github.com/seedds/nxnative) (MIT),
registers games faster than the app is rebuilt: on 2026-11-28 its `main` had 293 game folders, the engine the app bundles
179. With **Réglages › Profils en ligne** on, a game no bundled table knows is looked up in the engine's repository before
the provisional guess:

```
registered (bundle dm/games/<id>/game.tsv)
  else upstream cache (Documents/profiles-cache/<id>/, no request)
  else upstream fetched (seedds/nxnative, only when the switch is on)
  else provisional (derived from the extraction, as before)
```

The profile stage's last line says which path was taken, and the Build log repeats it in French:

```
profile: upstream seedds/nxnative@2caac44f409feff3d70c1db50dec7bb6921a5903 dm/games/0100C07018CA6000 (2 files, 966 bytes) -- game.py profile renders it
profile source: upstream fetched (seedds/nxnative@<commit> dm/games/<id> (n files, bytes))
profil : seedds/nxnative, téléchargé et vérifié
```

`profile source:` is one of `registered`, `upstream cache`, `upstream fetched`, `provisional`.

## What a game folder holds, and what the app takes

Measured on upstream `main` (2caac44, 2026-11-28) and on the bundled engine:

| file | read by | taken |
|---|---|---|
| `game.tsv` | the profile stage (rendered into `profile.tsv`, the host's `DM_PROFILE`); the rewrite (`modules`, build rows, JIT keys); the shader split (`shader_groups`, `shader_key_skip`); settings | yes (required) |
| `pso_manifest.tsv` | the host at a start (prewarm seed list beside the shader map, engine patches 0412/0413); stage 3 (`G` rows: mesh libraries); `pso_nowait_default` | yes |
| `bf_want.tsv`, `dual_want.tsv`, `geo_mesh.tsv`, `shader_facts_manual.tsv` | stage 3's translation (extra variants, mesh libraries, hand-written facts) | yes (none of the 114 new folders has the first three; two have `shader_facts_manual.tsv`) |
| `bench.tsv` | the host at a start | yes |
| `shader_seen.tsv` | the host at a start (the shaders the Mac playtests asked for, beside the shader map: engine patch 0545's `DM_PSO_SEEN_FIRST` builds the seed's tasks that name them first); no stage reads it | yes (added 2026-11-29; before, not taken) |
| `shader_map.tsv`, `shader_facts.tsv`, `shader_pairs.tsv`, `pso_pairs.tsv`, `shader_map.tsv.conflicts.tsv` | nothing on the phone: stage 3 makes its own from the game's RomFS and `main` (`SHADER_TABLES` are always the split's). They were the Mac's evidence and belong to the library they were made with. Upstream `main` no longer carries them at all (at the bundled base: 541 MB of `shader_map.tsv` for 179 games) | no |
| `patches.py` | build time only: `crates/ibuilder-rewrite/tools/gen_patch_tables.py` compiles them into the rewriter | no (logged: the game may need an app built from a newer engine) |
| `README.md`, `smoke.tsv`, `usage.tsv`, `validated.tsv`, `gl_capture.tsv`, `vk_capture.tsv`, `duo_anchor.c`, ... | the Mac's tests and notes, or C compiled into the host | no |

The taken set is exactly what `scripts/bundle-data.sh` bundles for a registered game. Sizes for the 114 folders upstream
has and the app does not: 9.6 KiB median, 12.1 MiB at most (one `pso_manifest.tsv`), 52.7 MiB for all of them.

## Version coupling, and the ref

- The bundled engine (`$IBUILDER_ENGINE_DM`, branch `nx2apple`, head `e9f2af6`) is upstream `94a0944` (2026-11-15) plus 56
  NX2Apple fork commits; `e9f2af6` does not exist upstream. At `94a0944` upstream had the same 179 games the app bundles, so
  **pinning to the bundled engine gives no new game at all**.
- `main` is 1095 commits ahead of `94a0944`. What changed that the taken files depend on:
  - the shader chain (`DMSH_CHAIN` 19d183a2b462 -> 7c0c514fde33): no taken file depends on it. `pso_manifest.tsv` names
    shaders by their control-section key and pipelines by `pso_skey`, whose size stayed 512 bytes (1024 hex); the two new
    fields of `main` sit in former padding. A row the shipped host cannot parse is skipped by the host (`pso_skey_parse`
    takes 864, 880, 1008 or 1024 hex); the check counts such rows and logs them.
  - `game.tsv`: `main` added `tex_copy_staging` (no new folder uses it) and `shader_covers` (one folder; `game.py` only
    validates it), and reads an unset `mem_map_limit` as "on for Switch 2" where the shipped host reads it as off. Of the
    113 new `game.tsv` (one folder has none), the only key outside the shipped schema is `shader_covers`, and all 113 render
    with this app's renderer (`ibuilder-profile upstream-check`).
- Chosen: **`main`, resolved to one commit at fetch time, with a compatibility check**. Every file of a folder comes from
  that commit (the files are fetched by commit SHA, each checked against the listing's size and git blob SHA-1), and the
  commit is recorded. The check refuses, by key name, a `game.tsv` with a key this app's engine does not know (the static
  schema in `upstream.rs` plus the keys of every table the app bundles, so an app built from a newer engine accepts its own
  keys); `shader_covers` is the one key known to be inert. A table that does not render (the same validation as a
  registered one) or names another title ID is refused. `profile_upstream_ref=<branch|tag|commit>` in the config pins
  another ref (the CLI's `--upstream-profiles REF`).
- What the check cannot see: a profile written against host features the shipped host lacks (a newer HLE service, a fix in
  the translator) and code patches (`patches.py`, logged). Such a game runs as well as the shipped host can run it; a
  newer app build is the fix, as for a provisional profile.

## The request

Two API calls and one download per taken file, all HTTPS, nothing but the title ID's path:

```
GET https://api.github.com/repos/seedds/nxnative/commits/main                         Accept: application/vnd.github.sha
GET https://api.github.com/repos/seedds/nxnative/contents/dm/games/<id>?ref=<commit>    Accept: application/vnd.github+json
GET https://raw.githubusercontent.com/seedds/nxnative/<commit>/dm/games/<id>/<file>    Accept: */*
```

No token, no cookie, no other header (the app: an ephemeral `URLSession`, no credential store, and it refuses any URL outside
those two prefixes; the Mac: `/usr/bin/curl -q`, so `~/.curlrc` is not read, `--proto =https`). The unauthenticated API
allows 60 requests an hour per address: a 403/429 "rate limit" is one log line and the provisional profile, and the next
build asks again. A 404 is remembered in `profiles-cache/.unknown/<id>` for 24 h, so an unknown game is not asked again at
every build. Timeouts: 20 s per request and 120 s per resource in the app, 15 s to connect and 120 s in all on the Mac.
Sizes: 1 MiB for a listing, 64 MiB per file, 96 MiB per folder (raised from 32 / 64 on 2026-11-30: see "Limits" under the newer tables).

## The cache

`Documents/profiles-cache/<id>/` holds the taken files and `provenance.txt` (repo, ref, commit, title ID, time, each file's
size and blob SHA-1, the names not taken). A fetch writes into `profiles-cache/.<id>.part-<pid>-<ns>/` and renames the folder
into place only once every file arrived whole and the checks passed; any failure removes it (a kill leaves a `.part-`
folder that the next fetch sweeps). A cached folder is checked again at each use (each file against its record, then the
same validation); a damaged one is removed and fetched again. The cache is used whether the switch is on or off: it is
local data, and using it sends nothing. **Vider le cache des profils** in Réglages removes it.

Every later stage finds the table where it finds a registered one: `ibuilder_pipeline::tsv::game_table_dir` looks in
`profile-derived/<id>` (this device's corrections), then the bundle, then `profiles-cache/<id>`; the rewrite's game folders,
the profile re-render after a heap check, the pack top-up and the prewarm default follow the same order. A provisional table
derived before an upstream one was found is moved to `profiles-cache/.replaced/<id>` (it would shadow it otherwise); a
heap-checked copy of a registered or upstream table stays, as for a registered game.

## The switch, and its default

Réglages › **Profils en ligne**: "L'ID du titre est envoyé à GitHub pour récupérer son profil ; rien d'autre ne part."
**Off by default.** A title ID says which game a player is
building, and GitHub sees it with the player's address. The usefulness is real (114 games get an engine-tuned profile
instead of a guess), so the provisional path says it in the Build log when the switch is off ("Réglages › Profils en ligne
pourrait en trouver un"), and the player decides. When on, `ChainRunner` passes `upstreamFetch` as `ibuilder_options.fetch`
and writes `profile_upstream=1`.

## Where it lives

| piece | file |
|---|---|
| lookup, checks, cache, provenance, git blob SHA-1 | `crates/ibuilder-profile/src/upstream.rs` |
| the derive path (registered, upstream, provisional; the `profile source:` line) | `crates/ibuilder-profile/src/derive.rs` |
| `upstream-check <dir>...` (the check, offline) | `crates/ibuilder-profile/src/bin/ibuilder-profile.rs` |
| the adapter (`profile_upstream`, `profile_upstream_ref`, the fetcher) | `crates/ibuilder-cli/src/adapters.rs` (`RustProfile`) |
| `--upstream-profiles [REF]` and the curl fetcher (Mac only) | `crates/ibuilder-cli/src/bin/ibuilder.rs` |
| the C ABI's `ibuilder_fetch_fn fetch; void *fetch_user;` (appended) | `crates/ibuilder-ffi/include/ibuilder.h`, `src/lib.rs` |
| the lookup order of the later stages | `crates/ibuilder-pipeline/src/tsv.rs`, `layout.rs`, `shaderpack.rs`, `profile.rs`, `settings.rs` |
| the switch, the URLSession GET, the French log line | `ios-app/HyperCore/Settings/UpstreamProfilesCard.swift`, `Engine/UpstreamProfiles.swift`, `Engine/ChainRunner.swift` |

## Newer tables for a bundled game

Until 2026-11-30 a game the app bundles never went online: upstream's later seed rows (`pso_manifest.tsv`) and seen shaders
(`shader_seen.tsv`) never reached it. With **Profils en ligne** on, the app now also compares the games of the Library with the
repository and keeps the newer **start-time tables**.

### Which tables

| table | refreshed | why |
|---|---|---|
| `pso_manifest.tsv` (`S`, `C`, `R`, `M` rows) | yes | the host reads it at a start (prewarm seed list) |
| `pso_manifest.tsv` `G` rows | **never** | mesh pairs: stage 3's input. They stay the pack's own, so the manifest never says more than the library was built from. An upstream `G` row that differs is said (`[ORANGE]`) |
| `shader_seen.tsv`, `bench.tsv` | yes | the host reads them at a start |
| `bf_want`, `dual_want`, `geo_mesh`, `shader_facts_manual` | **never** | they change the shader BUILD (`table_changes_the_build`); a library built from one set must not meet another |
| `game.tsv` | **compared, never taken** | its rows are rendered into the build's inputs (`modules`, `shader_groups`, `shader_key_skip`, the rewrite, `profile.tsv`) next to start-time ones such as `fps_target`; replacing it would change a build the library was not made with. The keys that differ upstream are listed in the record's notes (and the ones this engine does not know, as `validate_dir` refuses them) |

### The freshness rule

From the cheapest question to the dearest; each step that finds nothing new stops there (`crates/ibuilder-profile/src/refresh.rs`):

1. **A day.** Per game and for the index, at most one comparison a day. « Mettre à jour maintenant » may ask again, but still starts with step 2.
2. **One request for the commit** `main` is at (`commits/main`, `Accept: ...sha`). The same commit as the index of the last pass: nothing changed anywhere, nothing more is asked.
3. **One request for `dm/games`** at that commit (`git/trees/<commit>:dm/games`; the contents API stops at 1,000 folders, and an answer marked truncated is refused): every game folder with its git **tree SHA**. A game whose tree is the one its record holds is skipped with no request. This listing is also the upstream list of « Jeux compatibles ». One more small request reads `dm/gfx/nvn/dmsh_chain.h` (the engine's shader chain at that commit).
4. **A game whose tree changed** (or never compared): its listing, then each refreshable file's git **blob SHA** against the bundle's file (or the upstream cache's), hashed locally, and against the one already refreshed. Only a file that differs from both is downloaded.
5. Every download is checked against the listing's size and blob SHA-1 and read as UTF-8 text; any failure leaves the folder as it was (written in `.<id>.part-*`, renamed whole, the old folder moved aside and put back if the rename fails).

Budgets: a pass looks at **24 games** on the network at most (each is one listing request; the unauthenticated API allows 60 an hour); the rest is
`Deferred` for the next pass. A rate limit stops the pass at once; three failures in a row (offline) too.

The comparison by content hash is what decides; the commit and the tree SHA only save requests.

### When it may run (the app's, not the core's, to know)

`Engine/UpstreamRefresh.swift`: only with « Profils en ligne » on; **never while a build or a game runs** (`ChainRunner.running`, `RunJournal.running`, the game screen);
the automatic pass **never on a cellular or personal-hotspot connection (`NWPath.isExpensive`) nor in Low Data Mode (`isConstrained`)**, nor while the connection
is not yet known; the automatic pass has its own switch (« Vérifier tout seul », on by default once Profils en ligne is on). It runs 30 s after launch and when the app
comes back to the foreground (the core's own day keeps that cheap); the player's button goes through on any connection. The games it looks at: those of the Library and
those with a shader pack on the phone. What GitHub sees on top of the unknown-game case: the title IDs of those games (the path of each folder), which the switch's caption says.

### Where it lands, and how a pack takes it

`Documents/profiles-refresh/<id>/` holds the newer tables and `refresh.txt` (the commit, the folder's tree SHA, the time of the last comparison and of the
last change, each file's size and blob SHA-1, notes: unreadable pipeline rows, differing `game.tsv` keys). `index.tsv` is the last `dm/games` listing, `titles.tsv`
the names read for the list. The folder is next to `profiles-cache` and no stage reads it as a profile: the bundle stays the build's input.

`shaderpack::top_up_pack` (every boot of a game and every stage 3) now ends with `refresh_pack_tables`, the **one exception to "never overwrites"**:

* only the three names, only what the record names (size checked), and only once per blob: `Documents/shaders/<id>/refresh-applied.txt` stamps each applied or refused blob, so a start with nothing new reads one small file;
* the new file is written aside (`.<name>.part`) and **renamed over** the old one, which is first hard-linked as `<name>.prev` (one generation); the host never reads half a file;
* the log says which commit it came from: `shader pack: pso_manifest.tsv of <id> replaced by the newer one from seedds/nxnative@<commit12> (the previous file is pso_manifest.tsv.prev)`;
* `G` rows: see the table above (merged: the new file's other rows, the pack's own `G` rows).

The stage-3 build itself still reads the bundle's tables: a rebuild of a library uses the bundle's `G` rows, and only an app built from a newer engine brings upstream's.

### The shader chain, and keys the library lacks

The check is on the keys, not on the chain id alone. A seed row names a shader by its control-section key (`S`/`C` rows, `<16 hex>_<suffix>`), which is
column 4 of the library's `shader_map.tsv`; an `R` row names two of them inside its `pso_skey`, whose size stayed 512 bytes (see "Version coupling"). Against
upstream tables at a commit whose chain (`DMSH_CHAIN`) differs from the app's (`scripts/rust-shader-chain.txt`, `e2490ba328fe`):

* the pass **reads the chain at the index's commit and logs a mismatch** (Réglages shows it too); the tables are taken all the same, because most seed keys name the same game shaders;
* a row the host cannot parse (a `pso_skey` layout outside 864/880/1008/1024 hex, a row of an unknown kind) is **counted when downloaded** (`pso_manifest.tsv: n of m pipeline rows ...`, in the record's notes and the log), as `validate_dir` does for a cached table;
* when a table is applied, the shaders it names that the library's map lacks are **counted and logged** (`names N shaders, K of them not in this library's shader map`). They are harmless: the host skips a seed row
  whose shader is not in the map and counts it (`pipeline prewarm ...: shader keys not in the shader map (another game version) N`, engine patch 0412);
* a newer seed list or seen list that names **fewer of this library's shaders** than the one it replaces is **not applied** (`kept`, said once): the other chain or game version would lose rows for nothing.

### Limits

`MAX_FILE_BYTES` is now 64 MiB (was 32) and `MAX_TOTAL_BYTES` 96 MiB (was 64), the same figure as the pack top-up's `TOP_UP_MAX_BYTES` (was 32 MiB): Ocarina of
Time's seed list is about 25 MB with its pipeline rows (25,163 lines), 12 MiB was the largest on 2026-11-28 and upstream only adds rows, so the cap is 2.5 times the largest
known file. A file over the cap is left alone and said in the record's notes. Hashing and the censuses stream through 64 KiB buffers: nothing grows with the file.

## Compatible games (Réglages › Profils en ligne › Jeux compatibles)

Lists every game the engine knows: each `<bundle>/dm/games/<id>`, each upstream-cached profile, and (with the switch on) the folders of the last `dm/games` listing, refreshed at most daily
(« Actualiser la liste »; the titles of the online-only games, up to 60 per press, from each `game.tsv` on `raw.githubusercontent.com`, cached in `titles.tsv` by tree SHA).
For each game: title, title ID, source (**Embarqué** / **En ligne seulement**), « Démarrage rapide » (its seed list has rows), the seed and seen row counts, `version` (the `build` row),
`fps_target`, the first remark of its `game.tsv` header, and « Dans ta bibliothèque » for the games of the Library. Search by title, ID or remark; filters: all, library, bundled, online only.

**No status is shown, because none is carried.** Of the 179 bundled `game.tsv`, no key says compatibility or status (the keys are the schema above plus `shader_note`, which is
"<title> shaders"); six headers say the measured status is in the repository's `README.md`, which the app does not bundle (`bundle-data.sh` takes `game.tsv` and the small tables). The row then
links to the game's folder on the repository's site (`status_in_readme`), a link the player opens, not a request the app makes. An online-only game's quick-start line is unknown offline (its tables are not on the phone).

## The seed lists the app downloads

This one has nothing to do with the switch above: it asks nothing of nxnative and names no game. The seed lists of the bundled games (`dm/games/<id>/pso_manifest.tsv.gz`, 1,546 lists, 71 MB) are no
longer in the IPA. They are one file on this project's own releases, named after its SHA-256, and the bundle keeps its index, `dm/games/pso_lists.tsv` (how it is made and published:
[RELEASE-PIPELINE.md](RELEASE-PIPELINE.md), « Les listes de départ »).

* **The request**: one `Range` GET of one fixed URL, HTTPS only, on an ephemeral session with no cookie and no cache. The URL holds neither the name nor the ID of the game. GitHub sees the phone's address and which bytes were asked;
  the index is public, so whoever reads both could tell the game. « Tout télécharger » (Réglages › Moteur de Build) asks for everything, which tells nothing.
* **The check**: status 206, the exact `Content-Range`, not a byte more than asked, then the SHA-256 of each list. Anything else keeps nothing.
* **The place**: `Documents/seed-lists/<id>/pso_manifest.tsv.gz`, written aside then renamed, left out of the iCloud backup. It is a table source of the core like the bundle, ranked just after it (`tsv::game_table_sources`): the
  top-up puts it beside the shader map, where the engine has always read it. An app update keeps the folder; a list the new index describes with another SHA-256 is downloaded again.
* **When**: before a build (it waits 10 seconds at most, then goes on while the list arrives), when a built game that lacks its list starts, when the « Préparer les shaders » page of a game opens, before an export. None of them ever
  fails for a list.
* **Without it**: the build makes the same shader library (the `G` rows, which it reads, are in the index); « Essentiels », the shader counts and the order of the build have no list to follow; the game compiles more
  during its first session. The log says why in one line, and the next build, start or export tries again.
* « Démarrage rapide » and the row counts of « Jeux compatibles », and « Tessellation » / « Géométrie » of a game page, are read in the index: they need no list.
* An exported game carries its own list and never downloads anything.

| piece | file |
|---|---|
| cutting the lists out, the index, the check of an app and of the published file | `scripts/seed-lists.py` |
| the rules (index, ranges, what is refused), the store and the request | `ios-app/HyperCore/Engine/SeedListsLogic.swift`, `SeedListStore.swift` |
| when it asks, « Tout télécharger » | `ios-app/HyperCore/Engine/SeedLists.swift`, `Settings/SeedListsRow.swift` |
| the core's side: the store, the index's `G` rows and counts | `crates/ibuilder-pipeline/src/seedstore.rs` |

## Where the refresh lives

| piece | file |
|---|---|
| the pass, the index, the comparison, the list (`run_pass`, `games_list`, `status_json`) | `crates/ibuilder-profile/src/refresh.rs` |
| the record (`refresh.txt`), the refreshable names, the layout | `crates/ibuilder-pipeline/src/refresh.rs` |
| the safe replacement in the pack (`refresh_pack_tables`, the stamp) | `crates/ibuilder-pipeline/src/shaderpack.rs` |
| `ibuilder_upstream_refresh`, `_status`, `ibuilder_games_list` | `crates/ibuilder-ffi/src/upstream.rs`, `include/ibuilder.h` |
| when a pass may run, the network gate, the status | `ios-app/HyperCore/Engine/UpstreamRefresh.swift`, `App/RootView.swift` |
| the card (last refresh, commit, « Mettre à jour maintenant »), the list | `Settings/UpstreamProfilesCard.swift`, `Settings/CompatibleGamesView.swift` |

## Verified

- `cargo test --release -p ibuilder-profile --test unit upstream` (a fake GitHub behind the `Fetcher` trait, no network):
  fetched and rendered byte-identical to the same table registered; only the consumed files and only the four expected URLs;
  the second build from the cache with a fetcher that fails on any request; 404 then no request for a day; rate limit,
  timeout and a changed byte leave nothing behind; unknown key, unrenderable table and wrong title ID refused by name;
  `shader_covers` taken with a note; a damaged cache removed and fetched again; a provisional table set aside; a registered
  table wins over the cache.
- `crates/ibuilder-pipeline/src/tsv.rs`: the lookup order derived > bundle > upstream cache.
- `ibuilder-profile upstream-check` on the 113 upstream-only `game.tsv` of `main` (2026-11-28) against the bundled engine:
  113 checked, 0 refused, one note (`shader_covers`).
- Real fetch on the Mac (2026-11-28), Baten Kaitos I & II HD Remaster (`0100C07018CA6000`, upstream, not bundled), through
  the chain's profile stage (`ibuilder --exefs <stub ExeFS: main.npdm only> --bundle $IBUILDER_ENGINE_DM --upstream-profiles`):
  `profile source: upstream fetched (seedds/nxnative@2caac44f409feff3d70c1db50dec7bb6921a5903 dm/games/0100C07018CA6000 (2
  files, 966 bytes))`, the cache holding `game.tsv`, `pso_manifest.tsv`, `provenance.txt` (README.md skipped), `profile.tsv`
  rendered (40 rows). The second run, with curl's proxy pointed at a closed port so that any request fails, logged
  `profile source: upstream cache (...)`.
- The simulator app (iPhone 17, iOS 27.2), fresh install: the switch is off; turned on; `-runChain` on the same stub ExeFS
  fetched through `URLSession` (`upstream fetched`, Build log: "profil : seedds/nxnative, téléchargé et vérifié"), the next
  run was served by the cache (`upstream cache`), the card then listed 1 cached profile. That run also showed the settings
  sheet (`launcher.json`) needs the cache in its search path (fixed in `settings.rs`).
- Not verified on a device: the request from an iPhone's network (cellular, a captive portal), a real game built end to end
  from an upstream profile, and the boot of such a game.

### Verified for the newer tables and the list (2026-11-30)

- `cargo test -p ibuilder-profile --test refresh` (17 tests; a fake GitHub that keeps every URL asked and serves one commit at a time, no network): a bundled game gets the newer seed list and exactly five
  requests (commit, `dm/games`, chain header, the game's folder, the one table; nothing for `README.md` or `patches.py`); a table equal to the bundle's is not downloaded; only the three start-time tables are ever
  asked for (`bf_want`, `geo_mesh`, `shader_facts_manual`, `dual_want` never; `game.tsv` compared, never taken); an hour later no request at all; a day later with `main` unmoved one request (the commit); `main` moved but the
  game's tree the same: the `dm/games` listing and not the game's; the tree changed: only the changed table; a file already refreshed is kept, not downloaded; a changed byte, a non-UTF-8 table, a timeout, a rate limit
  (the pass stops at the first refused request), an 80 MiB table: the folder and record as they were, no `.part-` left; a budget of 2 games out of 5 leaves 3 for the next pass; a differing chain is logged and unreadable pipeline rows
  are counted; off means no request and no file; the list (bundle, index, titles, seed/seen counts, the README pointer, no invented status); the status for Réglages.
- `cargo test -p ibuilder-pipeline --test all pipeline_spec::refreshed_tables` (5 tests): a newer seed list replaces the pack's, the old stays as `.prev`, applied once (a second start logs nothing); `G` rows stay the pack's and a difference is
  `[ORANGE]`; a list naming fewer of the library's shaders is kept, said once; the seen list is replaced and `bf_want` never; a truncated refresh file changes nothing.
- `ibuilder-ffi` (`--features real-stages`): the three entry points answer from local files; a NULL fetch is "off" and writes nothing.

Not verified: the real network (no test asks the repository itself); the iPhone's `NWPath` (cellular, Low Data) and `URLSession` at the scale of 24 listings and a 25 MB table; the host reading a replaced
`pso_manifest.tsv` at a boot on a device; the `README.md` status of the 6 games that point at it (reachable only through the link).

### Engine v1.5.3 (nxnative 2b67b381 + NX2Apple v1.5.3): the bundled profiles (2026-12-02)

- The next tree (`target/host-work-next/engine`, = `target/engine-sync/base-next` for `dm/games`) registers **376** games (`dm/games/*/game.tsv`; 378 folders with
  `__pycache__` and `010037C022390000`, which has no table), against 266 at v1.5.2 and 179 in the shipped tree; all 179 shipped ones are still registered.
- `game.py` (ported in `crates/ibuilder-profile/src/game.rs`): `mem_alias_align` is a runtime profile row (`hle_profile.c set_kv` reads it; Spelunky 2 sets
  `0x100000000`), an unset `mem_map_limit` is written `-1` (the host decides: on for Switch 2), `tex_copy_staging` and `shader_covers` are validated.
  `screen_aspect` keeps `wide` / `both`, which the v1.5.3 `game.py` refuses, because `app/game-tables/0400486024DEC000` (Ocarina) still says `wide`.
  Checked: `python3 -B -I game.py profile` on all 376 tables against `tests/engine_all_games.rs` (`PROFILE_ORACLE_ALL`, `PROFILE_GAMES`): 376 identical.
- `upstream.rs`: `mem_alias_align`, `tex_copy_staging`, `shader_covers`, `render_cap` are schema keys now (71); the inert keys are `ios_seen_shaders`,
  `jit_boot_route`, `nro_optional` (upstream's NSP packer reads them, this app does not).
- `settings.py` (ported in `crates/ibuilder-ffi/src/launcher.rs`): `vi-hdr` / `vi-res` (the game's own `nn::vi` imports, read from the rewritten modules),
  `render_cap` in the render scale's `base`, Polish and Thai in the language list, a choice with one option left is drawn. Checked:
  `tests/launcher_oracle_all.rs` on all 376 tables x 3 variants: 1128 identical.
- Tables: v1.5.3 dropped `bf_want.tsv` everywhere and ships the prewarm seed list as `pso_manifest.tsv.gz` (326 games, 16 MB; 405 MiB unpacked).
  `scripts/bundle-data.sh` copies the `.gz` as it is and still carries the shipped tree's `bf_want.tsv` / `pso_manifest.tsv` (173 / 177 games).
  **Not done**: nothing in Rust reads `pso_manifest.tsv.gz` yet. The pack top-up (`ibuilder-pipeline` `shaderpack.rs`), the host's seed path
  (beside the shader map, where only the top-up puts it), stage 3's shader order (`ibuilder-shaderbuild`), the export and this upstream fetch / refresh
  (`CONSUMED`, `REFRESHABLE`: `main` has only `.gz` now) still look for `pso_manifest.tsv`, so the 149 games new in v1.5.3 get no seed list on the phone.
