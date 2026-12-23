#!/usr/bin/env python3
"""l10n.py -- the engine behind scripts/l10n-extract.sh and scripts/check-l10n.sh (docs/LOCALIZATION.md).

  l10n.py extract --derived DIR            read the .stringsdata the Swift compiler wrote (SWIFT_EMIT_LOC_STRINGS=YES) under DIR,
                                           write Localization/keys.tsv and regenerate fr.lproj/*.strings as identity
  l10n.py check [--langs en es zh-Hans fr] compare each language's files with keys.tsv (no build needed: fast)

keys.tsv, one row per key, UTF-8, tab separated, sorted by (table, key), first line is the header:

  table   key   source   specifiers   kind   locations

  table       Localizable | AppShortcuts | InfoPlist           (the .strings file the key belongs to)
  key         the key, TSV-escaped (\\\\ \\t \\n for backslash, tab, newline).  For Localizable it is the French source text
              with %@ / %lld ... where the code interpolates; for InfoPlist it is the Info.plist key.
  source      the French text to translate (equal to key, except for InfoPlist where it is the Info.plist value)
  specifiers  the format specifiers of the key in order, space separated (`%@ %lld`), `-` when none
  kind        translate | neutral   (neutral: no letter outside the specifiers: `%@ · %@`, `%lld`: needs no translation, and
              is not required in the language files)
  locations   `Folder/File.swift:line` of the first uses (at most 3), `; ` separated

Only the Python 3 standard library and `plutil` (macOS) are used.
"""
import argparse
import glob
import json
import os
import plistlib
import re
import subprocess
import sys

ROOT = os.path.abspath(os.path.join(os.path.dirname(__file__), '..'))
APP = os.path.join(ROOT, 'ios-app', 'HyperCore')
LOC = os.path.join(APP, 'Localization')
KEYS = os.path.join(LOC, 'keys.tsv')
INFO_PLIST = os.path.join(APP, 'Support', 'Info.plist')
SOURCE_LANG = 'fr'
LANGS = ['en', 'es', 'de', 'it', 'pt-BR', 'ja', 'ko', 'zh-Hans']
TABLES = ['Localizable', 'AppShortcuts', 'InfoPlist']

# printf-style specifiers: %@ %lld %d %u %f %.1f %02d %1$@ %%  (flags / width / precision are layout, not type)
# Space flag intentionally omitted: French typography writes "+27 % de ..." which would otherwise match "% d".
SPEC = re.compile(r'%(?:(\d+)\$)?[-+0#\']*(?:\*|\d+)?(?:\.(?:\*|\d+))?(hh|h|ll|l|q|L|z|t|j)?([@diouxXeEfFgGaAcCsSp%])')


# ------------------------------------------------------------------------------------------------------------------ helpers

def specifiers(text):
    """[(position or None, type token)] of the specifiers of `text`, `%%` excluded."""
    out = []
    for m in SPEC.finditer(text):
        if m.group(3) == '%':
            continue
        out.append((int(m.group(1)) if m.group(1) else None, (m.group(2) or '') + m.group(3)))
    return out


def spec_map(text):
    """{argument position: type token}.  A mix of positional and plain specifiers, conflicting types for the same
    position, or a stray `%` where `%%` was expected (when the string carries format specifiers) is reported as None."""
    items = specifiers(text)
    if items and '%' in SPEC.sub('', text):
        return None
    positional = [p for p, _ in items if p is not None]
    if positional and len(positional) != len(items):
        return None
    out = {}
    for i, (p, t) in enumerate(items, 1):
        idx = p if p is not None else i
        if idx in out and out[idx] != t:
            return None
        out[idx] = t
    return out


def spec_string(text):
    s = ' '.join('%' + t for _, t in specifiers(text))
    return s or '-'


def is_neutral(text):
    """Nothing to translate: outside the format specifiers only spaces, digits and symbols every language writes the same way.
    Punctuation that differs between languages (`.` `:` `,` `!` `?` `…` : French puts a space before `:`, Chinese has its own full stop)
    makes a key translatable."""
    return re.fullmatch(r'[\s\d·×→←—–✓✗%()/+\-°=<>|#*&]*', SPEC.sub('', text).replace('%%', '%')) is not None


def tsv_escape(s):
    return s.replace('\\', '\\\\').replace('\t', '\\t').replace('\n', '\\n').replace('\r', '\\r')


def tsv_unescape(s):
    out, i = [], 0
    while i < len(s):
        c = s[i]
        if c == '\\' and i + 1 < len(s):
            n = s[i + 1]
            out.append({'t': '\t', 'n': '\n', 'r': '\r', '\\': '\\'}.get(n, n))
            i += 2
        else:
            out.append(c)
            i += 1
    return ''.join(out)


def strings_escape(s):
    return s.replace('\\', '\\\\').replace('"', '\\"').replace('\n', '\\n').replace('\t', '\\t').replace('\r', '\\r')


def parse_strings(path):
    """[(key, value, line)] of a .strings file (quoted keys and values, /* */ and // comments).  Raises ValueError on bad syntax."""
    text = open(path, encoding='utf-8').read()
    i, n, line = 0, len(text), 1
    out = []

    def skip():
        nonlocal i, line
        while i < n:
            c = text[i]
            if c == '\n':
                line += 1
                i += 1
            elif c.isspace():
                i += 1
            elif text.startswith('/*', i):
                j = text.find('*/', i + 2)
                if j < 0:
                    raise ValueError('line %d: unterminated comment' % line)
                line += text.count('\n', i, j)
                i = j + 2
            elif text.startswith('//', i):
                j = text.find('\n', i)
                i = n if j < 0 else j
            else:
                return

    def string():
        nonlocal i, line
        if i >= n or text[i] != '"':
            raise ValueError('line %d: a quoted string was expected' % line)
        i += 1
        buf = []
        while i < n:
            c = text[i]
            if c == '"':
                i += 1
                return ''.join(buf)
            if c == '\\':
                i += 1
                if i >= n:
                    break
                e = text[i]
                if e in 'Uu' and re.match(r'[0-9a-fA-F]{4}', text[i + 1:i + 5]):
                    buf.append(chr(int(text[i + 1:i + 5], 16)))
                    i += 5
                    continue
                buf.append({'n': '\n', 't': '\t', 'r': '\r', '"': '"', '\\': '\\', "'": "'"}.get(e, e))
                i += 1
                continue
            if c == '\n':
                line += 1
            buf.append(c)
            i += 1
        raise ValueError('line %d: unterminated string' % line)

    while True:
        skip()
        if i >= n:
            return out
        ln = line
        key = string()
        skip()
        if i >= n or text[i] != '=':
            raise ValueError('line %d: "=" expected after the key' % line)
        i += 1
        skip()
        value = string()
        skip()
        if i >= n or text[i] != ';':
            raise ValueError('line %d: ";" expected' % line)
        i += 1
        out.append((key, value, ln))


def plutil_lint(path):
    try:
        r = subprocess.run(['plutil', '-lint', path], capture_output=True, text=True)
    except FileNotFoundError:
        # R7-1: Linux CI runners do not ship macOS `plutil`; `parse_strings` still validates `.strings` syntax.
        return True, ''
    return r.returncode == 0, (r.stdout + r.stderr).strip()


# ------------------------------------------------------------------------------------------------------------------ keys.tsv

def read_keys(path=KEYS):
    rows = []
    with open(path, encoding='utf-8') as f:
        header = f.readline().rstrip('\n').split('\t')
        for raw in f:
            raw = raw.rstrip('\n')
            if not raw:
                continue
            cols = raw.split('\t')
            r = dict(zip(header, cols))
            r['key'] = tsv_unescape(r['key'])
            r['source'] = tsv_unescape(r['source'])
            rows.append(r)
    return rows


# ------------------------------------------------------------------------------------------------------------------ extract

def info_plist_entries():
    with open(INFO_PLIST, 'rb') as f:
        plist = plistlib.load(f)
    out = {}
    for k, v in plist.items():
        if not isinstance(v, str) or '$(' in v:
            continue
        if k in ('CFBundleDisplayName', 'CFBundleName', 'NSHumanReadableCopyright') or re.fullmatch(r'NS.*UsageDescription', k):
            out[k] = v
    return out


def cmd_extract(args):
    derived = os.path.abspath(args.derived)
    files = glob.glob(os.path.join(derived, '**', '*.stringsdata'), recursive=True)
    if not files:
        print('l10n: no .stringsdata under %s (was the project built with SWIFT_EMIT_LOC_STRINGS=YES?)' % derived, file=sys.stderr)
        return 2
    entries = {}   # (table, key) -> [locations]
    used = skipped = 0
    for f in sorted(files):
        try:
            d = json.load(open(f, encoding='utf-8'))
        except ValueError:
            continue
        src = d.get('source') or ''
        if not src.startswith(APP + os.sep) or not os.path.exists(src):
            skipped += 1                       # a file that no longer exists, a generated one
            continue
        used += 1
        rel = os.path.relpath(src, APP)
        for table, items in d.get('tables', {}).items():
            for e in items:
                key = e.get('key', '')
                if key.strip() == '':
                    continue                   # an empty default argument (`label: LocalizedStringKey = ""`)
                loc = '%s:%d' % (rel, e.get('location', {}).get('startingLine', 0))
                lst = entries.setdefault((table, key), [])
                if loc not in lst:
                    lst.append(loc)
    # App Shortcut phrases: recent compilers no longer put the AppShortcuts table in the .stringsdata (the App Intents metadata step,
    # after the link this script tolerates failing, extracts them).  Without this the extract silently emptied fr.lproj/AppShortcuts.strings
    # and the AppShortcuts rows of keys.tsv; read the phrases from the Swift sources when the build gave none.
    if not any(t == 'AppShortcuts' for t, _ in entries):
        for table, key, loc in app_shortcut_phrases():
            lst = entries.setdefault((table, key), [])
            if loc not in lst:
                lst.append(loc)
    rows = []
    for (table, key), locs in entries.items():
        rows.append((table, key, key, spec_string(key), 'neutral' if is_neutral(key) else 'translate', locs))
    for k, v in info_plist_entries().items():
        rows.append(('InfoPlist', k, v, spec_string(v), 'translate', ['Support/Info.plist']))
    rows.sort(key=lambda r: (TABLES.index(r[0]) if r[0] in TABLES else 99, r[0], r[1]))
    os.makedirs(LOC, exist_ok=True)
    keys_tmp = KEYS + '.tmp.%d' % os.getpid()
    with open(keys_tmp, 'w', encoding='utf-8') as out:
        out.write('table\tkey\tsource\tspecifiers\tkind\tlocations\n')
        for table, key, source, spec, kind, locs in rows:
            out.write('\t'.join([table, tsv_escape(key), tsv_escape(source), spec, kind, '; '.join(sorted(locs, key=_loc_sort)[:3])]) + '\n')
    os.replace(keys_tmp, KEYS)
    # fr.lproj: every key maps to itself (InfoPlist: the key to the French value of Info.plist)
    fr = os.path.join(LOC, SOURCE_LANG + '.lproj')
    os.makedirs(fr, exist_ok=True)
    counts = {}
    for table in TABLES:
        mine = [r for r in rows if r[0] == table and (r[4] == 'translate' or table == 'AppShortcuts')]
        counts[table] = len(mine)
        write_strings(os.path.join(fr, table + '.strings'), mine, table)
    total = len(rows)
    translate = sum(1 for r in rows if r[4] == 'translate')
    print('l10n-extract: %d keys (%d to translate, %d neutral) from %d Swift files (%d stringsdata skipped)' %
          (total, translate, total - translate, used, skipped))
    for table in TABLES:
        n = sum(1 for r in rows if r[0] == table)
        t = sum(1 for r in rows if r[0] == table and r[4] == 'translate')
        print('  %-12s %4d keys, %4d to translate' % (table, n, t))
    print('  wrote %s and %s/{%s}.strings' % (os.path.relpath(KEYS, ROOT), os.path.relpath(fr, ROOT), ','.join(TABLES)))
    return 0


def app_shortcut_phrases():
    """[('AppShortcuts', phrase, 'rel/path.swift:line')] of every `phrases: [ "…" ]` literal under the app (`\\(.applicationName)` becomes
    `${applicationName}`, the form the AppShortcuts.strings keys take)."""
    out = []
    for path in sorted(glob.glob(os.path.join(APP, '**', '*.swift'), recursive=True)):
        text = open(path, encoding='utf-8').read()
        if 'AppShortcut' not in text:
            continue
        rel = os.path.relpath(path, APP)
        for m in re.finditer(r'phrases\s*:\s*\[(.*?)\]', text, re.S):
            line = text.count('\n', 0, m.start()) + 1
            for lit in re.finditer(r'"((?:[^"\\]|\\.)*)"', m.group(1)):
                key = re.sub(r'\\\(\s*\.applicationName\s*\)', '${applicationName}', lit.group(1))
                if '\\(' in key:
                    raise SystemExit('l10n-extract: %s:%d: an App Shortcut phrase interpolates something other than .applicationName' % (rel, line))
                out.append(('AppShortcuts', key, '%s:%d' % (rel, line)))
    return out


def _loc_sort(loc):
    f, _, n = loc.rpartition(':')
    return (f, int(n) if n.isdigit() else 0)


def write_strings(path, rows, table):
    with open(path, 'w', encoding='utf-8') as out:
        if table == 'Localizable':
            out.write('/* Generated by scripts/l10n-extract.sh: every key maps to itself (French is the source language).  Do not edit. */\n')
        elif table == 'AppShortcuts':
            out.write('/* Generated by scripts/l10n-extract.sh from IBuilderShortcuts (App/SiriShortcuts.swift).  Do not edit. */\n')
        else:
            out.write('/* Generated by scripts/l10n-extract.sh from Support/Info.plist.  Do not edit. */\n')
        for _, key, source, _, _, locs in rows:
            first = sorted(locs, key=_loc_sort)[0]
            first = first.rpartition(':')[0] if re.search(r':\d+$', first) else first
            out.write('\n/* %s */\n"%s" = "%s";\n' % (first.replace('*/', '* /'), strings_escape(key), strings_escape(source)))


# ------------------------------------------------------------------------------------------------------------------ check

def check_language(lang, rows, verbose):
    d = os.path.join(LOC, lang + '.lproj')
    problems = 0
    lines = []
    report = {}
    for table in TABLES:
        trows = [r for r in rows if r['table'] == table]
        if not trows:
            continue
        path = os.path.join(d, table + '.strings')
        label = '%s/%s.strings' % (lang + '.lproj', table)
        if not os.path.exists(path):
            lines.append('  %s: FILE MISSING' % label)
            problems += 1
            continue
        ok, msg = plutil_lint(path)
        syntax = []
        if not ok:
            syntax.append('plutil -lint: ' + msg.replace(path, label))
        try:
            entries = parse_strings(path)
        except ValueError as e:
            syntax.append(str(e))
            entries = []
        seen, dup = {}, []
        for k, v, ln in entries:
            if k in seen:
                dup.append('%s (lines %d and %d)' % (k, seen[k], ln))
            seen[k] = ln
        values = {k: v for k, v, _ in entries}
        byk = {r['key']: r for r in trows}
        missing = [r['key'] for r in trows if r['kind'] == 'translate' and r['key'] not in values]
        extra = [k for k in values if k not in byk]
        fmt = []
        identical = 0
        for k, v in values.items():
            r = byk.get(k)
            if not r:
                continue
            want = spec_map(r['key']) if table != 'InfoPlist' else spec_map(r['source'])
            got = spec_map(v)
            if got is None:
                fmt.append((k, 'invalid format specifiers (mixed positional/plain, conflicting types, or unescaped %)'))
            elif want != got:
                fmt.append((k, 'specifiers %s, the key has %s' % (spec_string(v), spec_string(r['key'] if table != 'InfoPlist' else r['source']))))
            if lang != SOURCE_LANG and r['kind'] == 'translate' and v == (r['source'] if table == 'InfoPlist' else r['key']):
                identical += 1
        if lang == SOURCE_LANG and table != 'InfoPlist':
            fmt += [(k, 'fr must map the key to itself') for k, v in values.items() if k in byk and v != k]
        n_issue = len(missing) + len(extra) + len(fmt) + len(syntax) + len(dup)
        problems += n_issue
        report[table] = (len(missing), len(extra), len(fmt), len(syntax) + len(dup), identical)
        lines.append('  %-30s %4d entries | missing %d | extra %d | format %d | syntax %d%s' % (
            label, len(values), len(missing), len(extra), len(fmt), len(syntax) + len(dup),
            ' | identical-to-source %d (informational)' % identical if identical else ''))
        cap = None if verbose else 8
        for title, items in (('missing', missing), ('extra', extra), ('format', ['%s: %s' % (esc(k), m) for k, m in fmt]),
                             ('syntax', syntax + ['duplicate key ' + esc(x) for x in dup])):
            for it in (items if cap is None else items[:cap]):
                lines.append('      %-8s %s' % (title, esc(it) if title in ('missing', 'extra') else it))
            if cap is not None and len(items) > cap:
                lines.append('      %-8s ... and %d more (use -v)' % (title, len(items) - cap))
    return problems, lines


def esc(s):
    s = s.replace('\n', '\\n')
    return s if len(s) <= 110 else s[:107] + '...'


def cmd_check(args):
    if not os.path.exists(args.keys):
        print('check-l10n: %s not found: run scripts/l10n-extract.sh first' % os.path.relpath(args.keys, ROOT), file=sys.stderr)
        return 2
    rows = read_keys(args.keys)
    total = 0
    for lang in args.langs:
        problems, lines = check_language(lang, rows, args.verbose)
        total += problems
        print('%s: %s' % (lang, 'OK' if problems == 0 else '%d problem(s)' % problems))
        print('\n'.join(lines))
    n = sum(1 for r in rows if r['kind'] == 'translate')
    print('check-l10n: %d keys to translate in %s; %s' % (n, os.path.relpath(args.keys, ROOT), 'all languages OK' if total == 0 else '%d problem(s) in total: FAIL' % total))
    return 0 if total == 0 else 1


def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    sub = ap.add_subparsers(dest='cmd', required=True)
    e = sub.add_parser('extract')
    e.add_argument('--derived', required=True)
    c = sub.add_parser('check')
    c.add_argument('--keys', default=KEYS)
    c.add_argument('--langs', nargs='+', default=LANGS + [SOURCE_LANG])
    c.add_argument('-v', '--verbose', action='store_true')
    args = ap.parse_args()
    sys.exit(cmd_extract(args) if args.cmd == 'extract' else cmd_check(args))


if __name__ == '__main__':
    main()
