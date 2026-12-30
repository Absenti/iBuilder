# Lecteurs de formats par OTA

Un **lecteur de formats** apprend à l'app à trouver les shaders dans les fichiers d'un nouveau jeu : un type d'archive ou de conteneur qu'elle ne connaît pas. C'est un
petit texte, signé, importé depuis Fichiers. Il ne faut ni nouvelle IPA, ni certificat.

> État : écrit et testé sur le Mac. **Rien n'a tourné sur un iPhone.** Rien n'est publié et rien ne se télécharge tout seul.

## 1. Ce qu'un lecteur sait faire, et ne sait pas

Il sait :

- reconnaître un fichier (premiers ou derniers octets, extension, nom, taille minimale) ;
- lire des nombres et des tables, suivre des décalages, lire jusqu'à 4 fichiers voisins (`.idx` + `.dat`) ;
- décompresser avec les décodeurs de l'app : `deflate zlib gzip zstd lz4 lz4frame lzma xz lzo oodle lz5 brotli snappy yaz0 lz2k lzss` ;
- déchiffrer (`xor`, AES) quand la clé est dans le fichier ou dans le lecteur ;
- donner à l'app un morceau à fouiller, ou un shader précis.

Il ne sait pas :

- **traduire un nouveau type de shader** : il dit où sont les shaders, la traduction reste celle de l'app ;
- lire le programme du jeu (`main`), ses clés, ou un magasin fait de beaucoup de fichiers ;
- changer la lecture d'un format que l'app connaît déjà : les lecteurs intégrés passent toujours d'abord. Une nouvelle version d'un tel format demande une mise à jour de l'app ;
- écrire un fichier, aller sur le réseau, lancer quoi que ce soit : le langage n'a pas de quoi le dire.

Un jeu qui n'a pas besoin d'un lecteur garde exactement la même bibliothèque, les mêmes clés et les mêmes caches. Un jeu lu par un lecteur est relu si ce lecteur change, et
un jeu « sans shader » est relu quand un lecteur qui reconnaît un de ses fichiers arrive. Supprimer un lecteur ne retire rien aux jeux déjà faits.

## 2. Un exemple complet

Une archive `.dpk` : une magie, une table d'entrées de 44 octets, des fichiers parfois compressés.

```ibr
ibr 1
reader demo-pack 1 "Moteur Demo, archives .dpk"
match magic 0 "DPK1" and ext ".dpk"

# en-tête : la magie, le nombre d'entrées, le début de la table
let count = u32(file, 4)
let table = u32(file, 8)
need has(file, table, count * 44), "la table sort du fichier"

for i in 0..count {
    # une entrée : début, taille rangée, vraie taille, nom sur 32 octets
    let row = file[table + 44 * i..+44]
    let name = zstr(row, 12)
    if !ends(name, ".shader") { continue }
    let d = file[u32(row, 0)..+u32(row, 4)]
    let size = u32(row, 8)
    if size != len(d) { d = unpack("zlib|lz4", d, size) }
    scan d as f"/{name}"
}
```

Neuf vrais lecteurs de l'app réécrits dans ce langage servent de modèles : `crates/ibuilder-shadersplit/tests/readers/*.ibr` (`bpak` le plus simple, `liquid` avec des
fichiers voisins, `cpck` avec son propre décompresseur, `uepak` pour les paks d'Unreal).

## 3. Écrire un lecteur

L'outil se construit une fois : `cargo build --release --offline -p ibuilder-cli --bin ibuilder-reader`.

1. **Voir ce qui manque.** Quand un build ne trouve aucun shader, son log nomme les fichiers inconnus : `no reader for /data/a.dpk (81920 bytes) starts with 44 50 4b 31 … |DPK1…|`.
   Sur le Mac : `ibuilder-reader unknown RomFS.img` (ou un dossier).
2. **Écrire le texte**, puis `ibuilder-reader check demo.ibr` : une erreur donne sa ligne et sa raison.
3. **L'essayer sur un fichier** : `ibuilder-reader try demo.ibr a.dpk` dit combien de shaders il trouve, par étage, et affiche les lignes `log`.
4. **L'essayer sur un jeu entier** : `shadersplit … --readers demo.ibr`.
5. **Augmenter la révision** (le nombre après le nom) à chaque version donnée à quelqu'un. Ce qui décide d'une relecture est l'empreinte du texte, sans ses commentaires.
   Cela vaut aussi pour un lecteur qui ne lit que des morceaux donnés par un autre (`scan`) : un jeu dont un lecteur a donné des morceaux que l'app n'a pas su lire seule est
   relu quand un tel lecteur (sans `beside`) arrive ou change, même s'il n'y avait rien trouvé.

## 4. Le langage

Un lecteur est du texte UTF-8 (256 Ko au plus). `#` commence un commentaire. Les retours à la ligne ne comptent pas. Deux types : les **nombres** (entiers de 64 bits signés) et les **octets**.
Tout est vérifié : une lecture hors du fichier, une addition qui déborde ou une division par zéro arrête le lecteur avec une erreur, jamais l'app.

### En-tête

| Ligne | Sens |
|---|---|
| `ibr 1` | la version du langage |
| `reader nom révision "Titre"` | nom en minuscules, chiffres et `-`, 32 caractères au plus |
| `match test and test …` | à quoi on reconnaît un fichier ; plusieurs lignes `match` = l'une ou l'autre |
| `beside var ".dat"` | un fichier voisin, même nom avec cette extension, ou un nom entier dans le même dossier ; 4 au plus |

Les tests : `magic décalage "octets"` (négatif : depuis la fin), `ext ".dpk"`, `name "fichier.bin"`, `size >= n` (jamais seul). Majuscules et minuscules se valent pour `ext` et `name`.

### Instructions

| Écriture | Sens |
|---|---|
| `let a = …`, `a = …` | une variable, son type est celui de sa première valeur |
| `if … { } else if … { } else { }`, `while … { }`, `break`, `continue` | |
| `for i in a..b { }` | `b` non compris |
| `for i in a..b parallel { }` | la dernière instruction du lecteur : ses tours sont partagés entre les cœurs, `scan` et `shader` ne vont alors que là. Un tour ne change aucune variable ni aucun tampon déclaré avant la boucle, et n'a ni `break` de cette boucle, ni `stop`, ni `skip` |
| `need condition, "raison"` | refuse le fichier si c'est faux |
| `fail "raison"`, `stop`, `skip` | refuse le fichier ; fini ; ce fichier n'est pas à moi |
| `try { } else { }` | le second bloc si le premier a échoué |
| `log "texte"` | une ligne dans le log |
| `fn nom(a: int, b: bytes) -> bytes { return … }` | une fonction ; elle voit `file` et ses voisins, pas les autres variables |
| `scan octets as "nom"` | l'app fouille ces octets comme un fichier ; suivi de `required`, n'y rien trouver est une erreur |
| `shader contrôle, code as "nom"` | un shader précis ; suivi de `pair`, ceux du même nom forment un programme |

`scan` suffit presque toujours : il reconnaît un shader compilé entier, ou un code suivi de sa section de contrôle. Une section de contrôle commence par `34 12 76 98` ; sa taille est à
`0x20`, celle du code à `0x704`.

### Expressions

- Nombres : `12`, `0xff`, `+ - * / %`, `<< >> & | ^`, `== != < <= > >=`, `&& || !`. Les comparaisons passent après les opérations sur les bits : `a & 3 == 0` veut dire `(a & 3) == 0`.
- Octets : `"DPK1"`, `"\x00\xff\n"` ; tranches `d[a..b]`, `d[a..]`, `d[a..+n]` ; un octet `d[i]` ; `==` et `!=`.
- Texte composé : `f"{nom}/{i:03}_{h:08x}"` ; `{x:#x}` écrit `0x…`, `{d:hex}` les octets en hexadécimal.

| Fonction | Rend |
|---|---|
| `u8 u16 u24 u32 u64 i8 i16 i32 i64 (d, position)` | un nombre, petit-boutiste ; `u16be`, `u32be`… gros-boutiste. Un `u64` au-dessus de 2^63 est refusé : `i64` pour un hash |
| `len(d)`, `min(a, b)`, `max(a, b)`, `align(v, n)` | |
| `find(d, octets)`, `find(d, octets, depuis)` | la position, ou -1 |
| `starts(d, x)`, `ends(d, x)`, `has(d, position, taille)` | 1 ou 0 ; `has` : la tranche est-elle dedans ? |
| `zstr(d, position)`, `clip(d, position, taille)` | le texte jusqu'au premier zéro ; la tranche, coupée au lieu de refusée |
| `lower(d)`, `number(d)` | en minuscules ; le nombre écrit en chiffres |
| `load(d)` | les mêmes octets, en mémoire : pour une table relue souvent |
| `crc32(d)`, `fnv1a(d)` | |
| `unpack("codec", d, taille)` | la sortie, de cette taille exactement ; `"zlib\|lz4"` essaie l'un puis l'autre |
| `unpack_max(…)`, `unpack_head(…)` | au plus cette taille ; seulement les premiers octets |
| `used()` | les octets d'entrée pris par le dernier `unpack` |
| `xor(d, clé)`, `aes_ecb(d, clé)`, `aes_cbc(d, clé, iv)` | |
| `stage(contrôle, code)` | l'étage : `VS PS GS HS DS CS TS MS RT`, 0 si ce n'est pas un shader |

Un **tampon** sert à fabriquer des octets : `let o = buf(taille_max)`, puis `push(o, octet)`, `append(o, d)`, `put8 put16 put32 put64 (o, v)` (et `put32be`…), `fill(o, octet, n)`,
`copy(o, recul, n)` (la recopie des LZ), `o[i]`, `o[i] = v`, `len(o)`, et `done(o)` pour en prendre les octets.

### Budgets

Par fichier : des calculs en proportion de sa taille, 384 Mo de mémoire, 256 Mo par tampon, 32 fois sa taille décompressée (256 Mo au moins), 2 millions de trouvailles. Au-delà, le
lecteur s'arrête, le fichier est laissé de côté et le log le dit. Les lecteurs lancés sur les morceaux donnés par `scan` prennent leurs calculs, leurs octets décompressés et la
profondeur de leurs appels sur ceux du fichier, qu'ils lisent le morceau, n'y trouvent rien ou le refusent.

Un lecteur qui se sert des codecs de l'app est 1,2 à 1,3 fois plus lent que le même en Rust. Un décompresseur écrit dans le langage est environ 30 fois plus lent (20 Mo/s) : à garder pour
les petits fichiers.

## 5. Signer et donner un pack

Un pack `.ibreaders` contient tous les lecteurs d'un éditeur. La clé est la même que pour un moteur ([HOST-OTA.md](HOST-OTA.md)) : `hc-ota-host genkey` en fait une, à ranger hors du dépôt.

```sh
IBN_SEED=<graine, 64 hexadécimaux> ibuilder-reader pack --key-env IBN_SEED --version 1 --out readers.ibreaders demo.ibr autre.ibr
ibuilder-reader verify readers.ibreaders --trusted ed25519:<ton empreinte>
```

`verify … --texts dossier` ressort les textes d'un pack : tout le monde peut relire ce qu'il fait.

| Décalage | Taille | Champ |
|---|---|---|
| 0x00 | 8 | magie `IBRDRS01` |
| 0x08 | 4 | version de format = 1 |
| 0x0C | 4 | taille du manifeste, qui finit le fichier |
| 0x10 | 32 | clé publique Ed25519 de l'éditeur |
| 0x30 | 64 | signature de `IBRDRS01 manifest v1\n ‖ clé ‖ manifeste` |
| 0x70 | … | manifeste JSON : `{"format":"ibreaders/1","title","version","created","readers":["texte", …]}` |

L'app vérifie dans cet ordre : structure, **signature**, JSON, règles, puis chaque lecteur est compilé. Un seul lecteur refusé refuse le pack. Rien n'est écrit avant la fin.

## 6. Dans l'app

Réglages › Avancé › **Lecteurs de formats** : importer un pack, voir sa version, son éditeur, sa date et sa liste, revenir à la version d'avant, supprimer.

- L'éditeur doit être de confiance : la question est celle du moteur, et **la liste est la même**. Faire confiance à un éditeur de lecteurs l'autorise donc aussi à fournir des moteurs.
- Un pack par éditeur, gardé entier dans `Documents/format-readers`, avec celui d'avant. Une version plus ancienne ne remplace pas une plus récente. Deux éditeurs ne peuvent pas fournir
  un lecteur du même nom.
- À chaque build, la signature et l'éditeur sont vérifiés de nouveau. Un fichier abîmé ou un éditeur retiré : ses lecteurs ne servent plus, le log le dit.
- Un jeu exporté en IPA n'en a pas besoin : ses shaders sont déjà trouvés.

« Chercher en ligne » est éteint par défaut. Allumé, il ajoute un bouton, et rien d'autre : un appui demande `readers.ibreaders` à la racine de `github.com/Absenti/iBuilder` (branche `main`), le même
fichier pour tout le monde, puis suit le même chemin que l'import. Il n'y a rien à cette adresse pour l'instant.
