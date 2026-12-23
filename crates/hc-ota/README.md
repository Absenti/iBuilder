# hc-ota — packs de profils signés

Un pack `.ibota` transporte un ou plusieurs `game.tsv` (profils de jeu, disposition
`Documents/profile-packs/<TitleID>/game.tsv`) et un manifeste JSON signé **Ed25519**. L'app vérifie le
pack hors-ligne contre les clés publiques des éditeurs auxquels l'utilisateur fait confiance
(`src/trusted.rs`; aucune clé n'est épinglée dans le binaire), puis l'installe de façon atomique.

## Format `IBOTA001` (version 1, little-endian)

| offset | taille | champ |
|---|---|---|
| 0x00 | 8 | magie `IBOTA001` |
| 0x08 | 4 | version de format = 1 |
| 0x0C | 4 | flags = 0 |
| 0x10 | 8 | `total_size` (longueur du fichier) |
| 0x18 | 4 | `manifest_len` |
| 0x1C | 4 | `manifest_crc32` |
| 0x20 | 4 | `profile_count` |
| 0x24 | 4 | `index_len` |
| 0x28 | 4 | `header_crc32` (CRC32 des 40 premiers octets) |
| 0x2C | 4 | réservé = 0 |
| 0x30 | 64 | signature Ed25519 détachée (`domaine ‖ manifeste`) |
| 0x70 | … | manifeste JSON |
| … | … | index : `u16 path_len`, chemin, `u64 offset`, `u64 size`, `sha256[32]`, `u32 crc32`, `u32 réservé` |
| … | … | blobs contigus, dans l'ordre de l'index |

Le manifeste porte les empreintes qui font foi (`path`, `title_id`, `version`,
`display_version`, `size`, `sha256`); l'index les répète et `verify` exige l'égalité des deux,
la contiguïté exacte des blobs et l'absence d'octets après le dernier.

Vérifications, dans cet ordre: structure et CRC d'en-tête → CRC du manifeste → signature (JSON
jamais désérialisé avant) → règles du manifeste (chemins, tailles, unicité, SHA-256 hex) →
cohérence index/manifeste → SHA-256 et CRC de chaque blob. Les chemins sont limités à
`<TitleID>/game.tsv` (16 hex majuscules): `../x`, absolu, `\`, sous-dossier supplémentaire ou
autre nom de fichier sont refusés.

## Ligne de commande

```console
$ hc-ota-pack --profiles Documents/games --key <64 hex> --version 4 \
              --title "Mon lot" --out mon-lot.ibota
$ hc-ota-verify --pack mon-lot.ibota --pubkey <64 hex>
$ hc-ota-verify --pack mon-lot.ibota --pubkey <64 hex> --games-dir Documents/games --dry-run
$ hc-ota-verify --pack mon-lot.ibota --pubkey <64 hex> --games-dir Documents/games --install
```

`hc-ota-pack` écrit `mon-lot.ibota` **et** `mon-lot.ibota.sig` (64 octets bruts).
`--print-pubkey` affiche la clé publique d'une graine, celle que l'utilisateur ajoute à ses éditeurs de confiance.

## Packs moteur (`IBHOST02`, `.ibhost`)

Le même crate porte la mise à jour du **moteur hôte** seul (module `host`, outil `hc-ota-host`): conteneur signé Ed25519 avec un
**autre domaine de signature**, qui **porte la clé de son éditeur** (aucune clé n'est épinglée: l'utilisateur choisit les éditeurs de confiance, à la
première rencontre, `src/host/trust.rs`), passerelle de
compatibilité (chaîne de shaders, ABI, symboles, bornes de build, relus dans la dylib), emplacements A/B avec historique, épingles et
retour arrière automatique. Voir `docs/HOST-OTA.md`.
