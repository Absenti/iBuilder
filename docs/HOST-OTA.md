# Mise à jour du moteur hôte seul (OTA), sûre par construction

**Question de départ** : « le moteur hôte ne va-t-il pas faire planter l'app ? ». Le moteur (`host-prebuilt.dylib`) est du code natif
qui tourne **dans** le processus de l'app (l'invité est en processus, `quit_game` termine l'app). Un mauvais moteur peut donc faire
tomber l'app, et une mise à jour du moteur sans nouvelle IPA ne vaut que si elle est **réversible sans l'intervention de
l'utilisateur** et **incapable de changer ce que l'app produit**. Ce document décrit ce qui est fait pour que ce soit vrai, et ce
qui ne peut pas l'être.

> État : écrit et testé sur le Mac (`cargo test`, vraie dylib de `dist/host/`, signature ad hoc réelle). **Rien n'a tourné sur un iPhone.**
> Rien n'est téléchargé nulle part : un pack est un fichier `.ibhost` posé dans Fichiers. **Aucune clé n'est épinglée dans l'app** : elle est
> libre, chacun peut avoir sa clé et signer ce qu'il veut ; c'est l'utilisateur qui choisit à qui il fait confiance, à la première rencontre,
> comme SSH (section 2). Un moteur d'un éditeur inconnu n'est jamais installé sans cette décision.

## 1. Ce que c'est

| pièce | où |
|---|---|
| format du pack `IBHOST02` (`.ibhost`) : clé de l'éditeur + manifeste Ed25519 + dylib | `crates/hc-ota/src/host/pack.rs`, `manifest.rs` |
| éditeurs de confiance (liste, empreintes, ajout, retrait) | `crates/hc-ota/src/host/trust.rs` |
| lecture de la dylib (plateforme, symboles exportés, chaîne de shaders) | `crates/hc-ota/src/host/macho.rs` |
| passerelle de compatibilité | `crates/hc-ota/src/host/gate.rs` |
| emplacements, historique, épingles, bascule, retour arrière | `crates/hc-ota/src/host/slots.rs` |
| outil de production (`genkey`, `fingerprint`, `inspect`, `pack`, `verify`) | `crates/hc-ota/src/bin/hc-ota-host.rs` |
| marqueur de démarrage (écrit avant le `dlopen`) | `crates/ibuilder-pipeline/src/sys/boot.rs` (`host_marker_begin` / `host_marker_end`) |
| ABI C (`ibuilder_host_*`) | `crates/ibuilder-ffi/src/host.rs`, `include/ibuilder.h` |
| app | `ios-app/HyperCore/Engine/HostStore.swift`, `Settings/EngineHostCard.swift` (Réglages › Avancé › Moteur), `Settings/TrustedPublishers.swift` (Keychain), `Settings/EnginePublishers.swift` (la question et « Ajouter une clé… ») |

Le moteur intégré à l'app reste **le repli permanent** : il n'est ni installé, ni supprimé, ni compté dans l'historique.

## 2. Qui peut fournir un moteur : des éditeurs que l'utilisateur choisit

Un pack moteur est du **code natif exécuté dans l'app**. La question est donc « qui a le droit d'en fournir ? ». L'app est open source :
il est normal que n'importe qui ait sa clé et signe ce qu'il veut. Il n'y a donc **aucune clé épinglée dans le binaire** ; chaque utilisateur
tient la liste de ceux auxquels il fait confiance, et ne la tient que de lui.

### Le modèle (confiance à la première rencontre)

* **Le pack porte la clé publique de son éditeur** (Ed25519), dans l'en-tête, et **la signature couvre cette clé et le manifeste**
  (`IBHOST02 manifest v1\n ‖ clé ‖ manifeste`). Modifier un bit de la clé invalide la signature ; un pack dont la signature ne correspond
  pas à la clé qu'il porte est refusé ; un pack sans clé (l'ancien `IBHOST01`) est refusé **en le nommant** (« pack moteur au format IBHOST01 (sans
  clé d'éditeur) : refusé… »). La signature prouve « ce pack vient du détenteur de cette clé » ; elle ne dit **pas** que cette clé est honnête.
* **L'identité d'un éditeur est son empreinte** : `ed25519:` + SHA-256 de la clé publique, 64 hexadécimaux (`hc-ota-host fingerprint <clé>`).
  Dans les listes l'app en montre une forme courte (`ed25519:a1b2c3d4…e5f60718`) ; à la question de confiance, la forme **entière**, par groupes de 8,
  pour la comparer à l'œil avec celle que l'éditeur a donnée par un autre canal. Seule l'empreinte entière décide : une forme abrégée n'est jamais acceptée.
* **La liste des éditeurs de confiance** (nom donné par l'utilisateur, empreinte, clé si on l'a, date d'ajout) est tenue par l'app **dans le
  Keychain** et passée à la bibliothèque Rust à chaque appel (`ibuilder_host_*`, paramètre `trusted`). La bibliothèque ne la persiste nulle part
  et **échoue fermé** : une liste absente, illisible, ou une entrée incohérente (empreinte qui n'est pas celle de la clé, nom invalide, doublon) = personne
  n'est de confiance. Sans éditeur de confiance on ne peut ni installer ni activer un moteur OTA ; **le moteur intégré, lui, n'en dépend jamais**.

### Ce que l'utilisateur voit

1. **Éditeur inconnu** : l'app *examine* le pack sans rien écrire (`ibuilder_host_assess` : authentique, compatible avec cette app, pas déjà gardé) puis
   demande **« Faire confiance à cet éditeur ? »** avec l'empreinte entière, le moteur proposé, l'explication (« lui faire confiance autorise cet éditeur à
   fournir du code natif à cette app, pour ce moteur et les suivants signés par la même clé ») et un champ pour **nommer** l'éditeur.
   *Oui* → l'éditeur est ajouté au Keychain puis l'installation se poursuit ; *non* (ou balayage vers le bas) → **rien n'est écrit**, personne n'est approuvé.
2. **Éditeur connu** : l'installation se fait sans question.
3. **Un autre éditeur alors qu'un premier est déjà de confiance** (plusieurs sont permis : par exemple la clé de la CI officielle et la clé de l'utilisateur) :
   la question est **posée de nouveau**, avec un avertissement renforcé (« tu fais déjà confiance à N éditeur(s) ; cette clé est DIFFÉRENTE… »), et un second
   avertissement si l'empreinte commence ou finit comme celle d'un éditeur approuvé sans être la même (clé fabriquée pour ressembler à une autre).
4. **Retirer un éditeur** (carte Moteur, avec confirmation) : ses moteurs déjà installés **restent listés** mais **ne peuvent plus être activés**
   (« l'éditeur de ce moteur n'est pas (ou plus) de confiance… ») tant qu'on ne lui refait pas confiance ; s'il est l'éditeur du moteur **actif**, ce moteur est
   abandonné au prochain build ou lancement (ou tout de suite si rien ne tourne) pour le dernier moteur `confirmed` **d'un éditeur de confiance**, sinon l'intégré
   (kind `untrusted` dans le bandeau ; le moteur n'est pas marqué « écarté » : ce n'est pas sa faute, il redevient utilisable dès que l'éditeur l'est). Supprimer, épingler
   restent possibles. **Le moteur intégré peut toujours être activé.**
5. **Ajouter une clé…** : coller la clé publique (64 hex) ou l'empreinte **entière** d'un éditeur, avec un nom, pour lui faire confiance à l'avance.

### Pourquoi le Keychain et pas un fichier de `Documents/engine/`

* `Documents` est visible et modifiable depuis Fichiers (et par tout ce qui écrit dans le bac à sable) : une liste de confiance qui y vivrait pourrait être
  éditée, ou restaurée depuis une sauvegarde, pour rendre « de confiance » n'importe quel éditeur. Un élément du Keychain ne se modifie pas depuis Fichiers ;
  `AfterFirstUnlockThisDeviceOnly` le tient hors des sauvegardes iTunes/Finder, il survit à une réinstallation par-dessus (même identifiant de bundle), et reste
  lisible après le premier déverrouillage (un lancement en arrière-plan, Keychain verrouillé, ne doit pas être pris pour « personne n'est de confiance »).
* **Ce que cela ne couvre pas** : du code qui tourne déjà dans le bac à sable de l'app peut appeler le même Keychain (et pourrait de toute façon écrire dans
  `Documents/engine`, voir « Le reste du modèle »). Une IPA re-signée avec un autre identifiant d'application (autre compte) **ne voit pas** ces éléments : la
  liste est alors vide, c'est le côté sûr — il faut refaire confiance. Le build simulateur, signé sans identifiant d'application, n'accepte pas le Keychain (-34018) :
  la liste n'y est gardée **qu'en mémoire jusqu'à la fermeture de l'app** (comme les secrets NAS), et la carte le dit.

### Le reste du modèle

* **La graine privée ne vit jamais dans le dépôt** : `hc-ota-host genkey` la tire de `/dev/urandom`, l'affiche une fois et ne la garde nulle part ;
  `hc-ota-host pack` ne la reçoit que par `--key-env <VAR>` (jamais en argument : `ps` et l'historique du shell la verraient). Les tests génèrent des clés jetables.
  La graine de développement publique de `IBOTA001` (README de `hc-ota`) **ne vaut pas** pour les moteurs : autre domaine de signature (`IBHOST02 manifest v1\n`
  contre `IBOTA001 manifest v1\n` ; un test vérifie qu'une signature de pack de profils n'authentifie pas un moteur) et aucune confiance par défaut.
* **Ce que le modèle ne couvre pas** : la compromission d'une graine d'éditeur de confiance (le remède est de retirer l'éditeur et d'en faire confiance à une
  nouvelle clé), ni un attaquant qui écrit déjà dans le bac à sable de l'app (il pourrait écrire n'importe quoi, dont un `state.json` : l'emplacement est
  de toute façon revérifié par hash à chaque lancement, voir section 5, mais ce n'est pas une frontière de sécurité contre lui).
* **Vérifié en entier avant la moindre écriture**, dans cet ordre : structure → CRC d'en-tête → CRC du manifeste → **signature par la clé que le pack porte**
  (le JSON n'est pas lu avant) → règles du manifeste → taille et SHA-256 de la dylib → lecture de la dylib → passerelle → **éditeur de confiance**. Une
  installation refusée n'écrit rien (pas même `Documents/engine`) ; seule l'étape de signature écrit, dans `engine/staging/`, vidé
  au succès comme à l'échec.
* **Signée dans l'app avec le certificat de l'utilisateur** (`gameapp_sign`, zsign + `.p12` du Keychain, la même porte que l'export) avant
  la première utilisation : iOS ne charge pas un binaire non signé. Sans certificat, l'installation est refusée en français
  (« importe ton .p12 (Réglages › Avancé › Certificat) »), il n'y a pas de repli ad hoc. L'étape 4 de la chaîne re-signe de toute façon le
  framework assemblé ; la signature de l'emplacement garantit que la dylib gardée est un binaire valide et chargeable, et son hash est
  revérifié à chaque build.
* **À chaque build et chaque lancement**, la confiance est revérifiée comme la compatibilité (`resolve`) : un moteur dont l'éditeur n'est plus dans la liste n'est pas chargé.
  Un moteur gardé sans empreinte d'éditeur (impossible aujourd'hui : tout pack en porte une) serait traité comme d'un éditeur inconnu.

## 3. Format `IBHOST02`

Little-endian. Même discipline que `IBOTA001` (signature détachée, JSON lu après la signature), un seul « blob » (la dylib), plus **la clé de l'éditeur**.

| offset | taille | champ |
|---|---|---|
| 0x00 | 8 | magie `IBHOST02` (l'ancien `IBHOST01`, sans clé d'éditeur, est refusé par son nom) |
| 0x08 | 4 | version de format = 1 |
| 0x0C | 4 | flags = 0 |
| 0x10 | 8 | `total_size` |
| 0x18 | 4 | `manifest_len` |
| 0x1C | 4 | `manifest_crc32` |
| 0x20 | 8 | `host_len` |
| 0x28 | 4 | `header_crc32` (CRC32 des 40 premiers octets) |
| 0x2C | 4 | réservé = 0 |
| 0x30 | 32 | **clé publique Ed25519 de l'éditeur** |
| 0x50 | 64 | signature Ed25519 de `domaine ‖ clé de l'éditeur ‖ manifeste` (domaine `IBHOST02 manifest v1\n`) |
| 0x90 | … | manifeste JSON, puis la dylib (jusqu'à la fin du fichier, sans octet en trop) |

Manifeste (`ibhost/1`), signé tel quel :

```json
{ "format": "ibhost/1", "title": "…", "version": 7, "created": "2026-11-29", "platform": "ios",
  "engine": { "base": "nxnative a3663659", "series": "NX2Apple 54 + engine-patches 0401..0550", "label": "0550" },
  "host":   { "file": "host.dylib", "size": 7025576, "sha256": "…64 hex…" },
  "chain":  "6c53446391cc",
  "abi":    { "app_abi": 1, "hyper_abi": 1, "symbols": ["dm_host_probe_boot", "…"] },
  "app":    { "min_build": 0, "max_build": 0 } }
```

* `host.sha256` : la dylib **telle que produite** (avant signature) : c'est le nom de l'emplacement.
* `chain` : la chaîne de shaders de l'hôte (12 hexadécimaux), **relue dans la dylib** par l'outil de production et par l'app.
* `abi.app_abi` : `IBUILDER_ABI_VERSION` (`ibuilder.h`) ; `abi.hyper_abi` : `HYPER_ABI_VERSION` (`contracts/hyper_abi.h`) ;
  `abi.symbols` : ce que le moteur déclare fournir. `app.min_build` / `max_build` : bornes incluses du `CFBundleVersion`
  (`yyyymmddhhmm`), `max_build` 0 = sans borne.
* `created` est une date en clair posée par le producteur : la bibliothèque n'a ni horloge ni réseau.

## 4. La passerelle de compatibilité

Elle est appliquée **deux fois** : à l'installation (manifeste **et** dylib) et, sur ce que l'emplacement a retenu, à chaque
activation, à chaque build et à chaque lancement (une mise à jour de l'app peut rendre un moteur déjà installé incompatible).

La dylib est **l'autorité** : la plateforme (`LC_BUILD_VERSION`), les symboles (arbre d'exports de dyld, parcouru avec un budget de
nœuds) et la chaîne (premier jeton de 12 hexadécimaux isolé de ses chaînes imprimables : ce que fait `scripts/bundle-data.sh` pour l'app)
sont lus dans ses octets ; le manifeste n'est qu'une affirmation qui doit leur être égale.

| refus | texte (extrait) | à faire |
|---|---|---|
| chaîne du moteur ≠ chaîne de l'app | « …demande une mise à jour de l'app, pas un moteur seul — toutes les bibliothèques de shaders de tous les jeux seraient refusées » | **mise à jour de l'app** |
| manifeste et dylib se contredisent (chaîne, plateforme) | « pack incohérent, refusé » | refaire le pack |
| `app_abi` ou `hyper_abi` ≠ celui de l'app | « …demande une mise à jour de l'app » | **mise à jour de l'app** |
| symbole que l'app résout et que la dylib n'exporte pas | « il manque N symboles que l'app résout dans le moteur : … » (nommés) | refaire le moteur |
| symbole annoncé par le manifeste et absent de la dylib | « le manifeste annonce … que la dylib n'exporte pas » | refaire le pack |
| plateforme (`ios` / `sim`) | « moteur pour la plateforme … » | autre pack |
| build de l'app hors de `[min_build, max_build]` | « cette app est la version N, ce moteur est fait pour … » | autre pack |

La liste de symboles de l'app est `REQUIRED_COMMON` + `REQUIRED_IOS_ONLY` (`gate.rs`) : celle de `scripts/build-host.sh`
(`REQ_COMMON`, `REQ_ios`) et des `host_symbol(..)` de `boot.rs`. **Elle doit suivre ces fichiers** (à la main : le script n'est pas dans
la zone de cette tâche).

### Ce qui demande toujours une mise à jour de l'app

* **un changement de chaîne de shaders** (c'est le cas de la tentative `docs/ENGINE-UPSTREAM-SYNC.md` : `6c53446391cc` → `ce42b3f44d72`) :
  l'étape 3 Rust de l'app produit les bibliothèques d'une chaîne donnée ; un moteur d'une autre chaîne les refuserait toutes ;
* un changement d'ABI (`IBUILDER_ABI_VERSION`, `HYPER_ABI_VERSION`) ou des symboles que l'app résout ;
* tout ce que le moteur lit et que l'app produit autrement : formats des tables de jeux, `DMSRC002`, interfaces `hyper_abi.h`… La passerelle
  ne les voit pas : c'est au producteur du pack de ne publier qu'un moteur qui lit ce que cette app écrit (et à `app.min_build` /
  `max_build` de le dire).

## 5. Emplacements, historique, bascule

```text
Documents/engine/
  hosts/<sha256>/host.dylib   signée        hosts/<sha256>/slot.json  manifeste authentifié + signature
  active                      "bundled" ou un sha256 (écrit en dernier, atomiquement)
  state.json                  l'historique : une entrée par moteur gardé (le plus récent d'abord), N, dernier retour arrière, journal
  boot.marker                 écrit par l'étape 5 avant le dlopen
  staging/                    brouillon d'une installation
```

* **Historique** : une installation **ne supprime jamais** le moteur qu'elle remplace. On garde N moteurs OTA (**3 par défaut**, réglable de 1 à 10
  dans la carte), plus l'intégré, jamais compté. Le plus ancien au-delà de N ne part **qu'après la confirmation** du nouveau (une partie
  terminée normalement) : pendant l'essai on en garde donc N + 1. Ne part jamais : l'actif, un moteur épinglé, un moteur encore à l'essai.
  (Épingler beaucoup de versions peut dépasser N : c'est voulu.)
* **Épingler** : une version épinglée n'est jamais retirée automatiquement ; seul « Supprimer » (avec confirmation) la retire.
* **Utiliser cette version** : n'importe quelle version gardée, plus ancienne comme plus récente, ou le moteur intégré. Refusé :
  pendant un build ou une partie ; pour une version dont la chaîne, l'ABI, la plateforme, les bornes de build ou les symboles ne
  conviennent plus à cette app (elle reste **affichée**, grisée, avec la raison) ou dont le fichier a disparu. Passer sur une version
  « écartée » est permis (l'utilisateur prend la décision) : elle repart à l'essai avec un compteur à zéro.
* **Supprimer** : jamais l'actif, jamais l'intégré ; confirmation dans l'app ; l'espace libéré est dit. **Espace** : la carte montre
  les octets occupés par les moteurs gardés.
* **Au lancement** (`resolve`, à chaque build et au lancement) : compatibilité avec l'app, présence, taille et **SHA-256 du fichier**
  (celui de la dylib signée, noté à l'installation). Au moindre écart, l'actif est abandonné pour le dernier moteur `confirmed`
  compatible, sinon l'intégré, et l'événement est inscrit (`last_rollback`, type `incompatible` ou `corrupt`). Un `state.json`
  illisible est mis de côté (`state.json.bad`) et ne bloque jamais l'app : on repart de l'intégré.
* **Jamais pendant un run** : toute installation, bascule, suppression est refusée tant que `Documents/gameapp.running` existe (le
  marqueur de run de l'app), qu'une partie est chargée dans ce processus (`host_handle`) ou que l'appelant le déclare (`ChainRunner.running`,
  qui désactive aussi les boutons). Le verdict du run précédent doit avoir été lu (`RunJournal.previousRun`, au lancement).
* **Conséquence sur les jeux construits** : chaque framework de jeu **contient** le moteur auquel il a été greffé. L'identité de
  framework (`framework_id`) est donc `sha256("ibhost-fw\n<id de l'app>\n<sha du moteur actif>")[..16]` quand un moteur OTA est actif
  (l'id de l'app tel quel pour l'intégré). Changer de moteur, **y compris par retour arrière**, rend les jeux construits « à reconstruire »
  — assemblage et signature, **pas** les shaders : leur bibliothèque est indexée par la chaîne, qui est la même par construction.
  Sans cela, un retour arrière laisserait les jeux déjà construits sur le moteur fautif.
  Un jeu construit par un autre moteur peut toutefois **se lancer avec le moteur qu'il contient** (« Prêt · moteur précédent ») quand sa bibliothèque
  de shaders est encore là et que l'interface app ↔ moteur (`HYPER_ABI_VERSION`) n'a pas changé : voir [BUILDING.md](BUILDING.md), « Booting with the
  earlier engine ». Pas avec un moteur que le retour arrière a écarté : ce jeu-là est « à reconstruire ». Ce démarrage écrit `host=previous` dans `boot.marker` : il n'est compté pour aucun moteur de l'historique.

## 6. Retour arrière automatique

Un moteur installé est **`pending`** jusqu'à ce qu'une partie avec lui se termine normalement (**`confirmed`**) ; le retour arrière
l'écarte (**`rolled_back`**, raison conservée). « Actif » n'est pas un état : c'est le pointeur `active`.

L'étape 5 écrit `Documents/engine/boot.marker` (`host=<sha|bundled>`, `pid=`) **avant le `dlopen`** ; si le démarrage revient elle y ajoute
`ended=returned`, ou `ended=dlopen-failed` / `ended=no-entry-point`. Le *Quitter* du joueur arrête l'hôte **dans** le processus
(`ibuilder_quit_game_in_process`) : le démarrage revient et écrit `ended=returned`. Sinon (réglage « Fermer l'app en quittant un jeu »,
limite de temps, hôte sans `dm_host_teardown_for_shell`) la partie se termine **en tuant le processus**
(`ibuilder_quit_game` : SIGTERM à soi-même) : la fin ne peut pas être écrite par le processus, elle est jugée **au lancement suivant**
(`ibuilder_host_reconcile`, appelé par `RunJournal.previousRun`) avec le verdict de `ibuilder_classify_previous_run_exit` :

| ce que le lancement trouve | pour le moteur du marqueur |
|---|---|
| `ended=returned`, ou verdict 0 / 1 / 5 (fin conçue, fin du joueur, sortie du jeu) | fin **propre** : compteur à 0 ; `pending` → `confirmed`, puis élagage à N |
| verdict 3 / 4 (faute dans l'invité, tué ou inconnu : Jetsam, chien de garde…) | fin **anormale** : compteur +1 |
| `ended=dlopen-failed` / `no-entry-point` | échec **dur** : compteur +2 |
| verdict 2 (sans sortie propre) ou aucun verdict | **non concluant** : rien ne change |

Un moteur `pending` dont le compteur atteint **2** est écarté : le pointeur passe au **dernier moteur `confirmed`** compatible et gardé
(jamais à un autre moteur encore à l'essai), sinon à l'intégré ; `last_rollback` et le journal l'enregistrent, et la carte montre le motif.
Le compteur se remet à zéro à chaque fin propre : « deux fois **de suite** ».

Limites assumées :

* un moteur déjà `confirmed` n'est **jamais** écarté automatiquement : un jeu lourd tué par Jetsam ne dit rien du moteur. On note
  les fins anormales (compteur et journal) ; l'utilisateur décide (« Utiliser cette version »).
* un moteur qui plante **à chaque** partie avant d'en finir une normalement est repris en deux lancements (un seul si le chargement échoue).
  Il fait donc planter l'app deux fois au pire avant le retour arrière : c'est le prix d'un jugement fondé sur des faits observés.
* si l'app n'est pas relancée entre deux démarrages (impossible en pratique : l'invité termine le processus), un marqueur non jugé est écrasé.
* un moteur qui corrompt les données de l'utilisateur ne sera pas vu par ce mécanisme (aucune fin anormale) : les sauvegardes et
  leurs instantanés (`Saves`) existent pour cela.

## 7. Produire un pack, et faire sa propre clé

### Faire sa propre clé (n'importe qui)

```console
$ hc-ota-host genkey
graine (SECRÈTE, hors du dépôt)  <64 hex>
clé publique (à donner)          <64 hex>
empreinte                        ed25519:<64 hex>
```

* La **graine** reste chez toi (gestionnaire de mots de passe, Keychain du Mac) : jamais dans un dépôt, un journal, une IPA. Qui la détient signe en ton nom.
* La **clé publique** et l'**empreinte** se donnent : à toi-même d'abord (« Ajouter une clé… » dans l'app, ou la question à la première installation), puis à
  quiconque voudra te faire confiance, par un canal de ton choix (page du projet, message, en main propre). `hc-ota-host fingerprint <clé publique>` recalcule
  l'empreinte (entière, courte, par groupes) ; celui qui reçoit ton pack la compare à celle de la question.
* Pas de rotation « officielle » : changer de clé, c'est faire confiance à une nouvelle clé (et retirer l'ancienne si elle est perdue ou compromise). Les moteurs
  déjà installés de l'ancienne clé restent listés, inutilisables tant qu'elle n'est pas de confiance.

### Produire et vérifier

```console
# lire ce que dit la dylib : plateforme, chaîne, exports, symboles de l'app manquants
$ hc-ota-host inspect --host dist/host/host-prebuilt-loadable-ios.dylib

# produire (la graine par l'environnement, jamais en argument) ; le pack embarque la clé publique correspondante
$ HC_HOST_SEED=<64 hex> hc-ota-host pack --host dist/host/host-prebuilt-loadable-ios.dylib --key-env HC_HOST_SEED \
    --version 7 --title "Moteur nxnative a3663659, révision 7" --engine-base "nxnative a3663659" \
    --engine-series "NX2Apple 54 + engine-patches 0401..0550" --engine-label "0550" --out moteur-r7.ibhost
éditeur (clé portée par le pack)  <64 hex>
empreinte                         ed25519:<64 hex>

# vérifier (la signature par la clé du pack), dire si l'éditeur est celui qu'on attend, et passer la passerelle contre une app donnée
$ hc-ota-host verify --pack moteur-r7.ibhost --trusted ed25519:<64 hex> --chain 6c53446391cc --build 202611291200
```

`pack` lit la chaîne, la plateforme et les exports **dans la dylib** et refuse de produire un pack dont le moteur n'exporte pas ce que
l'app résout (`--allow-incomplete` pour un essai). Le fichier `.ibhost` se dépose dans Fichiers ; Réglages › Avancé › Moteur › « Installer un moteur… ».
`verify` sans `--trusted` rappelle que la signature prouve l'éditeur, pas sa fiabilité.

### La CI officielle (documenté, rien n'est en place)

Le dépôt ne contient aucune graine et aucun secret n'a été créé. Si les releases officielles devaient publier des packs moteur signés, voici comment :

1. un mainteneur fait `hc-ota-host genkey` **hors du dépôt** ; la **graine** est rangée comme *secret de dépôt* (par exemple `HC_HOST_SEED`, dans les
   paramètres du dépôt › Secrets) ; la **clé publique** et l'**empreinte** sont publiées en clair (page de la release, `README`), signées autrement si possible
   (tag signé) ;
2. le workflow de release, après avoir construit le moteur, appelle `hc-ota-host pack … --key-env HC_HOST_SEED` avec le secret exposé **uniquement** à cette étape
   (`env:` de l'étape, jamais écrit ni affiché, jamais passé en argument), puis `hc-ota-host verify --pack … --trusted <empreinte publiée>` pour s'assurer que le
   pack sort bien avec l'éditeur annoncé, et joint le `.ibhost` à la release ;
3. un utilisateur qui veut les packs officiels fait confiance à **cette empreinte** (« Ajouter une clé… », ou en répondant oui à la question en la comparant à
   celle publiée) ; il peut aussi, en plus, avoir **sa propre clé** : plusieurs éditeurs sont permis ;
4. si le secret fuit, les utilisateurs retirent l'éditeur et font confiance à la nouvelle clé : l'app n'a pas besoin d'être reconstruite, aucune constante n'est à remplacer.

Le workflow `engine-bump` existe, inactif (`.github/workflows/engine-bump.yml`, voir `docs/RELEASE-PIPELINE.md`) : il publie l'IPA et la source SideStore, et **ne produit ni ne signe de pack moteur** aujourd'hui ; ajouter cette étape serait une décision à part.

## 8. La carte Réglages › Avancé › Moteur

Moteur actif (intégré, ou libellé + sha court), chaîne de shaders de l'app, espace des moteurs gardés ; bandeau du **dernier retour
arrière** (date, de → vers, motif) ; une ligne par version : **intégré / sha**, date d'installation, base du moteur, chaîne, taille, état
(*actif*, *confirmé*, *à l'essai*, *écarté* + motif), **l'éditeur** (nom et empreinte courte, ou « éditeur non approuvé » en orange), épingle, et « **Utiliser cette
version** » (grisé avec la raison si la version ne convient plus, si son éditeur n'est plus de confiance ou si un run est en cours), « **Épingler** », « **Supprimer** »
(confirmation) ; « Installer un moteur… » (toujours possible : la question de confiance est posée à l'installation d'un éditeur inconnu) ; « Revenir au moteur intégré » ;
**« Éditeurs de confiance »** : une ligne par éditeur (nom, empreinte courte, date d'ajout, nombre de moteurs installés de lui) avec **« Retirer »** (confirmation qui dit
ce qu'il advient de ses moteurs) et **« Ajouter une clé… »** (nom + clé publique ou empreinte entière, bouton « Coller ») ; « Versions gardées » (1 à 10) ; le journal du moteur.

## 9. Tests

`cargo test -p hc-ota --test host` (36), `-p hc-ota` (tests unitaires de `trust.rs`) et `-p ibuilder-ffi --test host_abi` (4), plus les tests unitaires de `macho.rs` et de `boot.rs` :

* pack : accepté (la clé de l'éditeur lue dans l'en-tête) ; clé échangée contre celle d'un autre, un bit de la clé ou de la signature changé, signature d'un
  pack de profils, signature absente, clé absente, clé faible : refusés (« signature ne correspond pas à la clé d'éditeur qu'il porte ») ; **ancien format `IBHOST01`
  (sans clé) refusé par son nom**, par `verify` comme par `assess` et `install` ; dylib altérée (hash) ; manifeste altéré (CRC, puis CRC refait
  sans re-signer : signature) ; pack tronqué ; octets en trop ; règles du manifeste ;
* **confiance** : éditeur inconnu → l'examen (`assess`) ne renvoie rien d'écrit et l'installation seule refuse (`Untrusted`) ; *non* → rien d'écrit, personne
  d'approuvé ; *oui* → éditeur ajouté sous le nom donné, installation, l'éditeur est dans la vue et dans `slot.json` ; éditeur connu → pas de question, pas de
  second ajout ; **deux éditeurs** (le second inconnu redemande, `others_trusted` pour l'avertissement renforcé) ; **éditeur retiré** → ses moteurs restent listés,
  `usable` faux avec la raison, `activate` refusé (`Untrusted`), le moteur actif abandonné au `resolve` (retour au dernier confirmé d'un éditeur de confiance, sinon
  l'intégré, sans le marquer « écarté »), le moteur intégré toujours activable, refaire confiance rend l'usage ; liste absente / illisible / falsifiée = personne ;
  empreintes abrégées refusées, clé faible refusée, ressemblances repérées ; un clé de confiance ne fait pas passer un pack falsifié ;
  CLI : `genkey`, `fingerprint`, `pack` (clé embarquée), `verify --trusted` ;
* **par l'ABI C** (`host_abi`, Mach-O synthétiques) : `trust_add` / `trust_list` / `trust_remove`, `assess` (JSON de la question), `install` refusé avec `IBUILDER_E_HOST_UNTRUSTED`,
  puis accepté, retrait → `usable` faux, `activate` refusé, `resolve` retombe sur l'intégré (`untrusted`), liste corrompue = personne ;
* passerelle : chaîne différente (« mise à jour de l'app ») ; manifeste qui ment sur la chaîne que porte la dylib ; symbole manquant nommé ;
  symbole annoncé et absent ; ABI ; plateforme ; bornes de build (incluses) ; rien d'écrit sur un refus ; éditeur inconnu ; sans certificat ;
* emplacements : installation signée et active à l'essai ; historique conservé à travers les installs ; borne N appliquée **après**
  confirmation ; épingle ; bascule manuelle vers une version plus ancienne et retour ; version plus ancienne incompatible affichée mais
  refusée (et repli au lancement) ; refus pendant un run (marqueur de l'app et raison de l'appelant) ; suppression ;
* machine d'états : une fin propre confirme ; deux fins anormales de suite → retour au dernier **confirmé** (pas à un moteur à l'essai),
  sinon à l'intégré ; une fin propre entre deux remet à zéro ; échec dur immédiat ; moteur confirmé jamais écarté ; non concluant ;
  fichier altéré / disparu / pointeur orphelin / historique illisible ;
* **de bout en bout avec la vraie dylib de `dist/host/`** : pack signé par une clé jetable, passerelle sur les vrais exports (3 361 ici : la
  dylib de `dist/host/` du dépôt principal précède `engine-patches/0550`, la passerelle la refuse en nommant `dm_romfs_set_fs_ops` ;
  avec le moteur courant — `IBUILDER_REAL_HOST=<dylib>` — le parcours complet passe), signature ad hoc réelle (`ibuilder-sign`, vérifiée),
  `resolve`, confirmation, retour arrière, via l'ABI C et le vrai marqueur de `boot.rs`.

## 10. Ce qui n'est pas vérifié (iPhone)

* le chargement réel d'un moteur OTA par `dlopen` après assemblage et signature (zsign, certificat réel) ;
* la signature de la dylib de l'emplacement par `gameapp_sign` avec un `.p12` (les tests utilisent la signature ad hoc de `ibuilder-sign`) ;
* le marqueur de démarrage et le verdict `ibuilder_classify_previous_run_exit` sur un vrai Jetsam / une vraie fin de partie ;
* le flux « Installer un moteur… » depuis Fichiers (sélecteur, copie, examen, **la feuille « Faire confiance à cet éditeur ? »**, signature, durée) et « Ajouter une clé… » (compilés avec
  l'IPA simulateur, **jamais vus à l'écran**) ;
* **le Keychain sur un iPhone** : écriture, relecture, survie à une réinstallation par-dessus, élément invisible d'une IPA signée avec un autre identifiant (liste vide = personne). Sur le
  simulateur le Keychain refuse (-34018) et la liste ne vit qu'en mémoire ;
* **l'export IPA** (`ibuilder-export`) compare l'identité du framework au `HyperBuild.plist` du bundle : avec un moteur OTA actif l'identité
  effective diffère, l'export demandera de reconstruire. À traiter dans `crates/ibuilder-export` (hors de la zone de cette tâche) ou en
  repassant sur le moteur intégré pour exporter.
* `scripts/framework-id.sh` / `bundle-data.sh` ne connaissent pas l'identité effective (elle n'existe qu'à l'exécution) : l'id du
  `HyperBuild.plist` reste celui du moteur intégré.

## 11. Les packs de profils (`.ibota`) suivent la même confiance

Les packs de profils (`IBOTA001`, `crates/hc-ota`, importés dans Réglages › Packs de profils) n'ont pas de clé d'éditeur dans leur format, et `hc-ota`
n'épingle aucune clé. Dans l'app, un pack est donc vérifié
contre les clés **de la même liste d'éditeurs de confiance du Trousseau** que celle du moteur (`TrustedPublishers`, passée au noyau à chaque appel ;
vide ou illisible = personne, échec fermé), et contre rien d'autre (`hc_ota::trusted`).

* la signature est essayée avec la clé de chaque éditeur de confiance qui en a une ; un éditeur ajouté par son empreinte seule n'a pas de clé : il ne peut pas
  être reconnu sur un pack qui ne porte pas la sienne, il est ignoré, pas deviné ;
* la clé de développement épinglée n'est **pas** essayée : quiconque connaît sa graine signerait un pack accepté ;
* il n'y a pas de « Faire confiance à cet éditeur ? » à l'installation (un pack ne montre aucune empreinte à comparer) : un signataire inconnu reçoit la raison
  et « Ajouter une clé… », la même feuille que pour le moteur ;
* la même clé peut signer un moteur et des profils (les domaines de signature restent distincts) ; la confiance donnée à un éditeur de moteur, la plus forte
  (du code natif), couvre ses profils (des données lues par la chaîne) ; le retirer de la liste retire les deux ;
* vérification complète avant toute écriture, installation tout ou rien, jamais par-dessus un profil plus récent, jamais pendant un build ou un jeu ;
  `Documents/profile-packs.json` n'est qu'un historique (rien ne le relit pour décider).

Tests : `crates/hc-ota/tests/trusted.rs`, `crates/ibuilder-ffi/tests/packs.rs`. Non vu sur un iPhone.
