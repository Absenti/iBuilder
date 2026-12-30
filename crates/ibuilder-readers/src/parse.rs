//! Tokens to the typed tree. Every name is resolved to a slot, every type and every arity is checked here: a reader that parses can fail on a file, never on itself.

use crate::lex::{Fmt, Lexed, P, Piece, SyntaxError, Tok, canonical, err, lex};
use crate::tree::*;
use std::collections::HashMap;
use std::sync::Arc;

/// The level of the language this build reads (`ibr 1`): a reader that needs a later one is refused by name
pub const LEVEL: i64 = 1;
/// the longest text of a reader
pub const MAX_TEXT: usize = 256 << 10;
/// nesting of statements, of an expression
const MAX_BLOCKS: u32 = 24;
const MAX_EXPR: u32 = 48;
/// levels of the tree an expression makes: its nesting, and the chains of operators in it
const MAX_DEEP: u32 = 80;
const MAX_VARS: usize = 400;

enum E {
    I(Int),
    B(Bytes),
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Int,
    Bytes,
    Buf,
}

struct Sig {
    index: u16,
    params: Vec<Ty>,
    ret: Option<Ty>,
}

/// The function being compiled
#[derive(Default)]
struct Scope {
    names: Vec<(String, Kind, u16)>,
    /// variables of each kind in use now, and at most
    used: [u16; 3],
    top: [u16; 3],
    ret: Option<Option<Ty>>,
    /// inside the `parallel` loop: the names declared before it, and the loops it is in itself
    share: Option<(usize, u32)>,
    /// has a `stop` or a `skip`
    ends: bool,
    loops: u32,
    blocks: u32,
    expr: u32,
    deepest_block: u32,
    deepest_expr: u32,
    /// nodes of the statement being read
    cost: u32,
    emits: bool,
    /// functions it calls
    calls: Vec<u16>,
}

struct Parser {
    t: Vec<Lexed>,
    i: usize,
    consts: Vec<Arc<[u8]>>,
    sigs: HashMap<String, Sig>,
    /// `file`, and the names of the ones beside it
    files: Vec<String>,
    s: Scope,
    parallel: bool,
    scans: bool,
}

const RESERVED: [&str; 43] = [
    "let", "if", "else", "while", "for", "in", "parallel", "break", "continue", "stop", "skip",
    "need", "fail", "log", "try", "fn", "return", "scan", "shader", "as", "pair", "required",
    "push", "append", "copy", "fill", "buf", "done", "match", "beside", "reader", "ibr", "and",
    "true", "false", "VS", "PS", "GS", "HS", "DS", "CS", "int", "bytes",
];

/// The stages `stage()` gives
const STAGES: [(&str, i64); 9] = [
    ("VS", 1),
    ("PS", 2),
    ("GS", 3),
    ("HS", 4),
    ("DS", 5),
    ("CS", 6),
    ("TS", 7),
    ("MS", 8),
    ("RT", 9),
];

fn width(name: &str) -> Option<Width> {
    let (n, big) = match name.strip_suffix("be") {
        Some(n) => (n, true),
        None => (name, false),
    };
    let (signed, bits) = match n.as_bytes().first()? {
        b'u' => (false, &n[1..]),
        b'i' => (true, &n[1..]),
        _ => return None,
    };
    let bytes = match bits {
        "8" if !big => 1,
        "16" => 2,
        "24" if !signed => 3,
        "32" => 4,
        "64" => 8,
        _ => return None,
    };
    Some(Width { bytes, big, signed })
}

pub(crate) fn compile(text: &str) -> P<(Program, String)> {
    if text.len() > MAX_TEXT {
        return err(
            1,
            format!(
                "lecteur trop long ({} octets, {MAX_TEXT} au plus)",
                text.len()
            ),
        );
    }
    let t = lex(text)?;
    let canon = canonical(&t);
    let mut p = Parser {
        t,
        i: 0,
        consts: Vec::new(),
        sigs: HashMap::new(),
        files: vec!["file".into()],
        s: Scope::default(),
        parallel: false,
        scans: false,
    };
    let prog = p.program()?;
    Ok((prog, canon))
}

impl Parser {
    fn line(&self) -> u32 {
        self.t[self.i.min(self.t.len() - 1)].line
    }
    fn peek(&self) -> &Tok {
        &self.t[self.i.min(self.t.len() - 1)].tok
    }
    fn next(&mut self) -> Tok {
        let t = self.peek().clone();
        if self.i < self.t.len() {
            self.i += 1;
        }
        t
    }
    fn fail<T>(&self, msg: impl Into<String>) -> P<T> {
        err(self.line(), msg)
    }
    fn is(&self, s: &str) -> bool {
        matches!(self.peek(), Tok::S(x) if *x == s)
    }
    fn is_word(&self, w: &str) -> bool {
        matches!(self.peek(), Tok::Id(x) if x == w)
    }
    fn eat(&mut self, s: &str) -> bool {
        let hit = self.is(s);
        if hit {
            self.i += 1;
        }
        hit
    }
    fn eat_word(&mut self, w: &str) -> bool {
        let hit = self.is_word(w);
        if hit {
            self.i += 1;
        }
        hit
    }
    fn want(&mut self, s: &str) -> P<()> {
        if self.eat(s) {
            return Ok(());
        }
        self.fail(format!("« {s} » attendu, {} trouvé", show(self.peek())))
    }
    fn word(&mut self) -> P<String> {
        match self.next() {
            Tok::Id(x) => Ok(x),
            t => {
                self.i -= 1;
                self.fail(format!("un nom est attendu, {} trouvé", show(&t)))
            }
        }
    }
    fn number(&mut self) -> P<i64> {
        let neg = self.eat("-");
        match self.next() {
            Tok::Int(n) => Ok(if neg { -n } else { n }),
            t => {
                self.i -= 1;
                self.fail(format!("un nombre est attendu, {} trouvé", show(&t)))
            }
        }
    }
    fn text(&mut self) -> P<Vec<u8>> {
        match self.next() {
            Tok::Str(s) => Ok(s),
            t => {
                self.i -= 1;
                self.fail(format!("un texte \"...\" est attendu, {} trouvé", show(&t)))
            }
        }
    }

    // ---- the header -----------------------------------------------------------------------------------------------------------------

    fn program(&mut self) -> P<Program> {
        if !self.eat_word("ibr") {
            return self.fail("un lecteur commence par « ibr 1 »");
        }
        let level = self.number()?;
        if level != LEVEL {
            return self.fail(format!(
                "ce lecteur demande la version {level} du langage, cette app lit la {LEVEL} : il faut une mise à jour de l'app"
            ));
        }
        if !self.eat_word("reader") {
            return self.fail("« reader nom révision \"titre\" » attendu");
        }
        let mut name = self.word()?;
        while self.eat("-") {
            name.push('-');
            match self.next() {
                Tok::Id(x) => name.push_str(&x),
                Tok::Int(n) => name.push_str(&n.to_string()),
                _ => return self.fail("nom de lecteur incomplet après « - »"),
            }
        }
        if !valid_name(&name) {
            return self.fail(format!(
                "nom de lecteur refusé : {name:?} (minuscules, chiffres et « - », 32 au plus)"
            ));
        }
        let revision = self.number()?;
        let Some(revision) = u32::try_from(revision).ok().filter(|r| *r > 0) else {
            return self.fail("la révision est un nombre à partir de 1");
        };
        let title = String::from_utf8(self.text()?)
            .ok()
            .map(|t| t.trim().to_string())
            .filter(|t| {
                !t.is_empty() && t.chars().count() <= 80 && !t.chars().any(char::is_control)
            });
        let Some(title) = title else {
            return self.fail("titre vide, trop long (80 caractères au plus) ou illisible");
        };
        let mut matches = Vec::new();
        while self.eat_word("match") {
            matches.push(self.tests()?);
        }
        if matches.is_empty() {
            return self
                .fail("il manque une ligne « match » : à quoi ce lecteur reconnaît ses fichiers");
        }
        let mut beside = Vec::new();
        while self.eat_word("beside") {
            let var = self.word()?;
            let file = String::from_utf8(self.text()?).unwrap_or_default();
            let plain = !file.is_empty()
                && file.len() <= 100
                && !file.contains(['/', '\\', '\0'])
                && file != "."
                && file != "..";
            if !plain {
                return self.fail(
                    "un fichier voisin se nomme par son extension (\".dat\") ou son nom, dans le même dossier",
                );
            }
            if beside.len() == 4 {
                return self.fail("quatre fichiers voisins au plus");
            }
            self.free_name(&var)?;
            self.files.push(var);
            beside.push(Beside { file });
        }
        // the functions' names first: one may call another written after it
        let body = self.i;
        self.signatures()?;
        self.i = body;
        let mut funcs: Vec<Func> = Vec::new();
        let mut main: Block = Vec::new();
        let mut callees: Vec<Vec<u16>> = Vec::new();
        let mut ends: Vec<bool> = Vec::new();
        // the `parallel` loop's line and the functions it calls
        let mut shared: Option<(u32, Vec<u16>)> = None;
        while *self.peek() != Tok::End {
            if self.is_word("fn") {
                let outer = std::mem::take(&mut self.s);
                funcs.push(self.function()?);
                callees.push(std::mem::take(&mut self.s.calls));
                ends.push(self.s.ends);
                self.s = outer;
            } else {
                if self.parallel {
                    return self
                        .fail("rien ne suit une boucle « parallel » : elle finit le lecteur");
                }
                let (line, calls) = (self.line(), self.s.calls.len());
                main.push(self.statement()?);
                if self.parallel {
                    shared = Some((line, self.s.calls[calls..].to_vec()));
                }
            }
        }
        // which functions give shaders, and which end the reader, by those they call
        loop {
            let mut again = false;
            for i in 0..funcs.len() {
                if !funcs[i].emits && callees[i].iter().any(|&c| funcs[c as usize].emits) {
                    funcs[i].emits = true;
                    again = true;
                }
                if !ends[i] && callees[i].iter().any(|&c| ends[c as usize]) {
                    ends[i] = true;
                    again = true;
                }
            }
            if !again {
                break;
            }
        }
        if let Some((line, calls)) = shared
            && let Some(&f) = calls.iter().find(|&&f| ends[f as usize])
        {
            let name = self.sigs.iter().find(|(_, s)| s.index == f);
            let name = name.map_or("?", |(n, _)| n);
            return err(
                line,
                format!(
                    "la boucle « parallel » appelle « {name} », qui fait « stop » ou « skip » : un cœur n'arrête que sa part des tours"
                ),
            );
        }
        if self.parallel && emits_before_last(&main, &funcs) {
            return self.fail(
                "avec une boucle « parallel », « scan » et « shader » ne vont que dans cette boucle",
            );
        }
        let main = Func {
            params: Vec::new(),
            body: main,
            slots: self.s.top,
            depth: self.s.deepest_block + self.s.deepest_expr,
            emits: true,
        };
        Ok(Program {
            name,
            revision,
            title,
            matches,
            beside,
            consts: std::mem::take(&mut self.consts),
            funcs,
            main,
            parallel: self.parallel,
            scans: self.scans,
        })
    }

    fn tests(&mut self) -> P<Vec<Test>> {
        let mut out = Vec::new();
        loop {
            let what = self.word()?;
            let lower = |b: Vec<u8>| {
                String::from_utf8(b)
                    .ok()
                    .map(|s| s.to_ascii_lowercase())
                    .filter(|s| !s.is_empty() && s.len() <= 100)
            };
            out.push(match what.as_str() {
                "magic" => {
                    let at = self.number()?;
                    let m = self.text()?;
                    if m.is_empty() || m.len() > 64 || !(-65_536..=65_536).contains(&at) {
                        return self.fail(
                            "« magic » : 1 à 64 octets, à 65536 octets au plus du début ou de la fin",
                        );
                    }
                    Test::Magic(at, m)
                }
                "ext" => match lower(self.text()?).filter(|e| e.starts_with('.')) {
                    Some(e) => Test::Ext(e),
                    None => return self.fail("« ext » attend une extension avec son point, \".dat\""),
                },
                "name" => match lower(self.text()?) {
                    Some(n) => Test::Name(n),
                    None => return self.fail("« name » attend un nom de fichier"),
                },
                "size" => {
                    self.want(">=")?;
                    match u64::try_from(self.number()?) {
                        Ok(n) => Test::MinSize(n),
                        Err(_) => return self.fail("taille négative"),
                    }
                }
                w => {
                    return self.fail(format!(
                        "test inconnu : « {w} » (magic, ext, name, size)"
                    ));
                }
            });
            if !self.eat_word("and") {
                break;
            }
        }
        if out.iter().all(|t| matches!(t, Test::MinSize(_))) {
            return self.fail("une taille ne suffit pas à reconnaître un fichier");
        }
        Ok(out)
    }

    fn signatures(&mut self) -> P<()> {
        let mut depth = 0i32;
        while *self.peek() != Tok::End {
            if self.is("{") {
                depth += 1;
            } else if self.is("}") {
                depth -= 1;
            } else if depth == 0 && self.eat_word("fn") {
                let (name, params, ret) = self.signature()?;
                if self.sigs.contains_key(&name) || builtin(&name) {
                    return self.fail(format!("la fonction « {name} » existe déjà"));
                }
                let index = self.sigs.len();
                if index >= 64 {
                    return self.fail("64 fonctions au plus");
                }
                self.sigs.insert(
                    name,
                    Sig {
                        index: index as u16,
                        params: params.iter().map(|p| p.1).collect(),
                        ret,
                    },
                );
                continue;
            }
            self.i += 1;
        }
        Ok(())
    }

    #[allow(clippy::type_complexity)] // a name, the parameters, what it returns: used twice, here
    fn signature(&mut self) -> P<(String, Vec<(String, Ty)>, Option<Ty>)> {
        let name = self.word()?;
        self.want("(")?;
        let mut params = Vec::new();
        while !self.eat(")") {
            if !params.is_empty() {
                self.want(",")?;
            }
            let n = self.word()?;
            self.want(":")?;
            params.push((n, self.ty()?));
            if params.len() > 12 {
                return self.fail("12 paramètres au plus");
            }
        }
        let ret = if self.eat("->") {
            Some(self.ty()?)
        } else {
            None
        };
        Ok((name, params, ret))
    }

    fn ty(&mut self) -> P<Ty> {
        match self.word()?.as_str() {
            "int" => Ok(Ty::Int),
            "bytes" => Ok(Ty::Bytes),
            t => self.fail(format!("type inconnu : « {t} » (int, bytes)")),
        }
    }

    fn function(&mut self) -> P<Func> {
        self.next(); // fn
        let (name, params, ret) = self.signature()?;
        self.s.ret = Some(ret);
        for (n, t) in &params {
            self.free_name(n)?;
            self.declare(
                n,
                match t {
                    Ty::Int => Kind::Int,
                    Ty::Bytes => Kind::Bytes,
                },
            )?;
        }
        let body = self.block()?;
        if ret.is_some() && !always_returns(&body) {
            return self.fail(format!("la fonction « {name} » peut finir sans « return »"));
        }
        Ok(Func {
            params: params.iter().map(|p| p.1).collect(),
            body,
            slots: self.s.top,
            depth: self.s.deepest_block + self.s.deepest_expr,
            emits: self.s.emits,
        })
    }

    // ---- names ------------------------------------------------------------------------------------------------------------------------

    fn free_name(&self, n: &str) -> P<()> {
        if RESERVED.contains(&n) || builtin(n) || STAGES.iter().any(|(s, _)| *s == n) {
            return self.fail(format!("« {n} » est un mot du langage"));
        }
        if self.s.names.iter().any(|(x, _, _)| x == n) {
            return self.fail(format!("« {n} » existe déjà ici"));
        }
        if self.sigs.contains_key(n) {
            return self.fail(format!("« {n} » est déjà une fonction"));
        }
        if self.files.iter().any(|f| f == n) {
            return self.fail(format!("« {n} » est déjà un fichier"));
        }
        Ok(())
    }

    fn declare(&mut self, n: &str, k: Kind) -> P<u16> {
        if self.s.names.len() >= MAX_VARS {
            return self.fail("trop de variables");
        }
        let slot = self.s.used[k as usize];
        self.s.used[k as usize] += 1;
        let top = &mut self.s.top[k as usize];
        *top = (*top).max(slot + 1);
        self.s.names.push((n.to_string(), k, slot));
        Ok(slot)
    }

    fn find(&self, n: &str) -> Option<(Kind, u16)> {
        self.s
            .names
            .iter()
            .rev()
            .find(|(x, _, _)| x == n)
            .map(|(_, k, s)| (*k, *s))
    }

    fn buffer(&mut self) -> P<u16> {
        let n = self.word()?;
        match self.find(&n) {
            Some((Kind::Buf, s)) => {
                self.own(&n)?;
                Ok(s)
            }
            _ => self.fail(format!("« {n} » n'est pas un tampon (let {n} = buf(max))")),
        }
    }

    /// `n` is about to be written: in a `parallel` loop only what a turn declares may be. Each core starts its share of the turns from the values before the loop, so what one turn left
    /// for the next would be lost at each share's start, on a file big enough to be shared only
    fn own(&self, n: &str) -> P<()> {
        if let Some((before, _)) = self.s.share
            && self.s.names[..before].iter().any(|(x, _, _)| x == n)
        {
            return self.fail(format!(
                "« {n} » est déclaré avant la boucle « parallel » : un tour ne change que ses propres variables et tampons, les cœurs ne les partagent pas"
            ));
        }
        Ok(())
    }

    // ---- statements ---------------------------------------------------------------------------------------------------------------------

    fn block(&mut self) -> P<Block> {
        self.want("{")?;
        self.s.blocks += 1;
        self.s.deepest_block = self.s.deepest_block.max(self.s.blocks);
        if self.s.blocks > MAX_BLOCKS {
            return self.fail(format!("plus de {MAX_BLOCKS} blocs l'un dans l'autre"));
        }
        let (names, used) = (self.s.names.len(), self.s.used);
        let mut out = Vec::new();
        while !self.eat("}") {
            if *self.peek() == Tok::End {
                return self.fail("il manque une accolade « } »");
            }
            out.push(self.statement()?);
        }
        self.s.names.truncate(names);
        self.s.used = used;
        self.s.blocks -= 1;
        Ok(out)
    }

    fn statement(&mut self) -> P<Stmt> {
        let line = self.line();
        self.s.cost = 0;
        let (kind, cost) = self.kind()?;
        while self.eat(";") {}
        Ok(Stmt {
            line,
            cost: cost.max(1),
            kind,
        })
    }

    /// the nodes read since the statement began (taken before its blocks, whose statements count their own)
    fn cost(&self) -> u32 {
        self.s.cost + 1
    }

    fn kind(&mut self) -> P<(Do, u32)> {
        let word = match self.peek() {
            Tok::Id(w) => w.clone(),
            t => {
                let m = format!("une instruction est attendue, {} trouvé", show(t));
                return self.fail(m);
            }
        };
        self.i += 1;
        let k = match word.as_str() {
            "let" => {
                let n = self.word()?;
                self.free_name(&n)?;
                self.want("=")?;
                if self.eat_word("buf") {
                    self.want("(")?;
                    let max = self.int()?;
                    self.want(")")?;
                    Do::Buf(self.declare(&n, Kind::Buf)?, max)
                } else {
                    match self.expr()? {
                        E::I(e) => Do::Int(self.declare(&n, Kind::Int)?, e),
                        E::B(e) => Do::Bytes(self.declare(&n, Kind::Bytes)?, e),
                    }
                }
            }
            "if" => {
                let c = self.int()?;
                let cost = self.cost();
                let yes = self.block()?;
                let no = if self.eat_word("else") {
                    if self.is_word("if") {
                        // `else if`: a level of its own, as a block would be
                        self.s.blocks += 1;
                        self.s.deepest_block = self.s.deepest_block.max(self.s.blocks);
                        if self.s.blocks > MAX_BLOCKS {
                            return self
                                .fail(format!("plus de {MAX_BLOCKS} blocs l'un dans l'autre"));
                        }
                        let s = self.statement()?;
                        self.s.blocks -= 1;
                        vec![s]
                    } else {
                        self.block()?
                    }
                } else {
                    Vec::new()
                };
                return Ok((Do::If(c, yes, no), cost));
            }
            "while" => {
                let c = self.int()?;
                let cost = self.cost();
                self.s.loops += 1;
                let body = self.block()?;
                self.s.loops -= 1;
                return Ok((Do::While(c, body), cost));
            }
            "for" => {
                let n = self.word()?;
                self.free_name(&n)?;
                if !self.eat_word("in") {
                    return self.fail("« for i in a..b { } »");
                }
                let from = self.int()?;
                self.want("..")?;
                let to = self.int()?;
                let cost = self.cost();
                let parallel = self.eat_word("parallel");
                if parallel {
                    if self.s.ret.is_some() || self.s.blocks > 0 || self.parallel {
                        return self.fail(
                            "une seule boucle « parallel », hors de toute fonction et de tout bloc",
                        );
                    }
                    self.parallel = true;
                }
                let (names, used) = (self.s.names.len(), self.s.used);
                let var = self.declare(&n, Kind::Int)?;
                self.s.loops += 1;
                if parallel {
                    self.s.share = Some((names, self.s.loops));
                }
                let body = self.block()?;
                if parallel {
                    self.s.share = None;
                }
                self.s.loops -= 1;
                self.s.names.truncate(names);
                self.s.used = used;
                return Ok((
                    Do::For {
                        var,
                        from,
                        to,
                        body,
                        parallel,
                    },
                    cost,
                ));
            }
            "break" | "continue" => {
                if self.s.loops == 0 {
                    return self.fail(format!("« {word} » hors d'une boucle"));
                }
                if word == "break" && self.s.share.is_some_and(|(_, l)| l == self.s.loops) {
                    return self.fail(
                        "« break » d'une boucle « parallel » : chaque cœur fait sa part des tours, aucun n'arrête les autres",
                    );
                }
                if word == "break" {
                    Do::Break
                } else {
                    Do::Continue
                }
            }
            "stop" | "skip" => {
                if self.s.share.is_some() {
                    return self.fail(format!(
                        "« {word} » dans une boucle « parallel » : un cœur n'arrête que sa part des tours"
                    ));
                }
                self.s.ends = true;
                if word == "stop" { Do::Stop } else { Do::Skip }
            }
            "need" => {
                let c = self.int()?;
                let why = if self.eat(",") {
                    Some(self.bytes()?)
                } else {
                    None
                };
                Do::Need(c, why)
            }
            "fail" => Do::Fail(self.bytes()?),
            "log" => Do::Log(self.bytes()?),
            "try" => {
                let cost = self.cost();
                let a = self.block()?;
                let b = if self.eat_word("else") {
                    self.block()?
                } else {
                    Vec::new()
                };
                return Ok((Do::Try(a, b), cost));
            }
            "return" => {
                let Some(ret) = self.s.ret else {
                    return self.fail("« return » hors d'une fonction (« stop » finit le lecteur)");
                };
                Do::Return(match ret {
                    None => None,
                    Some(Ty::Int) => Some(Arg::Int(self.int()?)),
                    Some(Ty::Bytes) => Some(Arg::Bytes(self.bytes()?)),
                })
            }
            "scan" => {
                let d = self.bytes()?;
                if !self.eat_word("as") {
                    return self.fail("« scan octets as nom »");
                }
                self.s.emits = true;
                self.scans = true;
                let name = self.bytes()?;
                Do::Scan(d, name, self.eat_word("required"))
            }
            "shader" => {
                let ctl = self.bytes()?;
                self.want(",")?;
                let code = self.bytes()?;
                if !self.eat_word("as") {
                    return self.fail("« shader contrôle, code as nom »");
                }
                let name = self.bytes()?;
                self.s.emits = true;
                Do::Shader {
                    ctl,
                    code,
                    name,
                    pair: self.eat_word("pair"),
                }
            }
            "push" => {
                self.want("(")?;
                let o = self.buffer()?;
                self.want(",")?;
                let v = self.int()?;
                self.want(")")?;
                Do::Push(o, v)
            }
            "append" => {
                self.want("(")?;
                let o = self.buffer()?;
                self.want(",")?;
                let v = self.bytes()?;
                self.want(")")?;
                Do::Append(o, v)
            }
            "copy" | "fill" => {
                self.want("(")?;
                let o = self.buffer()?;
                self.want(",")?;
                let a = self.int()?;
                self.want(",")?;
                let n = self.int()?;
                self.want(")")?;
                if word == "copy" {
                    Do::Copy(o, a, n)
                } else {
                    Do::Fill(o, a, n)
                }
            }
            w if w
                .strip_prefix("put")
                .and_then(|r| width(&format!("u{r}")))
                .is_some() =>
            {
                let wd = width(&format!("u{}", &w[3..])).unwrap_or(Width {
                    bytes: 1,
                    big: false,
                    signed: false,
                });
                self.want("(")?;
                let o = self.buffer()?;
                self.want(",")?;
                let v = self.int()?;
                self.want(")")?;
                Do::PutInt(o, wd, v)
            }
            w if self.sigs.contains_key(w) && self.is("(") => {
                let (index, args, _) = self.call(w)?;
                Do::Call(index, args)
            }
            w => match self.find(w) {
                Some((Kind::Buf, o)) if self.eat("[") => {
                    self.own(w)?;
                    let at = self.int()?;
                    self.want("]")?;
                    self.want("=")?;
                    Do::Set(o, at, self.int()?)
                }
                Some((Kind::Buf, _)) => {
                    return self.fail(format!(
                        "« {w} » est un tampon : push, append, copy, fill, {w}[i] = v"
                    ));
                }
                Some((k, s)) => {
                    self.own(w)?;
                    self.want("=")?;
                    if k == Kind::Int {
                        Do::Int(s, self.int()?)
                    } else {
                        Do::Bytes(s, self.bytes()?)
                    }
                }
                None => {
                    self.i -= 1;
                    return self.fail(format!("« {w} » : ni une instruction, ni une variable"));
                }
            },
        };
        Ok((k, self.cost()))
    }

    // ---- expressions --------------------------------------------------------------------------------------------------------------------

    fn int(&mut self) -> P<Int> {
        match self.expr()? {
            E::I(e) => Ok(e),
            E::B(_) => self.fail("un nombre est attendu ici, pas des octets"),
        }
    }
    fn bytes(&mut self) -> P<Bytes> {
        match self.expr()? {
            E::B(e) => Ok(e),
            E::I(_) => self.fail("des octets sont attendus ici, pas un nombre"),
        }
    }
    fn expr(&mut self) -> P<E> {
        self.level(0)
    }

    fn deeper<T>(&mut self, f: impl FnOnce(&mut Self) -> P<T>) -> P<T> {
        self.s.expr += 1;
        self.s.deepest_expr = self.s.deepest_expr.max(self.s.expr);
        if self.s.expr > MAX_EXPR {
            return self.fail("expression trop imbriquée");
        }
        let r = f(self);
        self.s.expr -= 1;
        r
    }

    /// What was read since `deepest_expr` was set to `expr` is now the left side of one more node
    fn wrapped(&mut self) -> P<()> {
        self.s.deepest_expr += 1;
        if self.s.deepest_expr > MAX_DEEP {
            return self.fail("expression trop imbriquée : coupe-la avec « let »");
        }
        Ok(())
    }

    /// the binary operators, loosest first
    fn level(&mut self, l: usize) -> P<E> {
        const LEVELS: [&[(&str, Option<Op>)]; 9] = [
            &[("||", None)],
            &[("&&", None)],
            &[
                ("==", Some(Op::Eq)),
                ("!=", Some(Op::Ne)),
                ("<=", Some(Op::Le)),
                (">=", Some(Op::Ge)),
                ("<", Some(Op::Lt)),
                (">", Some(Op::Gt)),
            ],
            &[("|", Some(Op::Or))],
            &[("^", Some(Op::Xor))],
            &[("&", Some(Op::And))],
            &[("<<", Some(Op::Shl)), (">>", Some(Op::Shr))],
            &[("+", Some(Op::Add)), ("-", Some(Op::Sub))],
            &[
                ("*", Some(Op::Mul)),
                ("/", Some(Op::Div)),
                ("%", Some(Op::Rem)),
            ],
        ];
        let Some(ops) = LEVELS.get(l) else {
            return self.unary();
        };
        let before = std::mem::replace(&mut self.s.deepest_expr, self.s.expr);
        let mut a = self.level(l + 1)?;
        let mut chain = 0;
        while let Some((sign, op)) = ops.iter().find(|(s, _)| self.is(s)).copied() {
            self.i += 1;
            chain += 1;
            if chain > 32 {
                return self.fail("expression trop longue : coupe-la avec « let »");
            }
            // a left-leaning chain nests in the tree, and so does the one of a tighter operator at its left end: each operator counts as depth
            self.wrapped()?;
            let b = self.deeper(|p| p.level(l + 1))?;
            self.s.cost += 1;
            a = match (a, b, op) {
                (E::I(Int::Var(a)), E::I(Int::Const(b)), Some(op)) => E::I(Int::OpVar(op, a, b)),
                (E::I(a), E::I(b), Some(op)) => E::I(Int::Op(op, a.into(), b.into())),
                (E::I(a), E::I(b), None) if sign == "&&" => E::I(Int::AndThen(a.into(), b.into())),
                (E::I(a), E::I(b), None) => E::I(Int::OrElse(a.into(), b.into())),
                (E::B(a), E::B(b), Some(Op::Eq)) => E::I(Int::Same(a.into(), b.into())),
                (E::B(a), E::B(b), Some(Op::Ne)) => {
                    E::I(Int::Not(Int::Same(a.into(), b.into()).into()))
                }
                (E::B(a), E::B(b), Some(Op::Add)) => E::B(Bytes::Text(vec![
                    Part::Bytes(a, Fmt::Plain),
                    Part::Bytes(b, Fmt::Plain),
                ])),
                _ => return self.fail(format!("« {sign} » entre ces deux types")),
            };
            if l == 2 {
                break; // a < b < c means nothing here
            }
        }
        self.s.deepest_expr = self.s.deepest_expr.max(before);
        Ok(a)
    }

    fn unary(&mut self) -> P<E> {
        if self.is("-") || self.is("!") {
            let neg = self.eat("-");
            if !neg {
                self.i += 1;
            }
            self.s.cost += 1;
            return self.deeper(|p| match p.unary()? {
                E::I(Int::Const(n)) if neg => Ok(E::I(Int::Const(-n))),
                E::I(e) if neg => Ok(E::I(Int::Neg(e.into()))),
                E::I(e) => Ok(E::I(Int::Not(e.into()))),
                E::B(_) => p.fail("un nombre est attendu ici, pas des octets"),
            });
        }
        // `d[...]`, as often as it is written
        let before = std::mem::replace(&mut self.s.deepest_expr, self.s.expr);
        let mut e = self.atom()?;
        let mut chain = 0;
        while self.is("[") {
            let E::B(d) = e else {
                return self.fail("« [ » ne va qu'après des octets");
            };
            self.i += 1;
            chain += 1;
            self.s.cost += 1;
            if chain > 16 {
                return self.fail("trop de tranches à la suite");
            }
            self.wrapped()?;
            e = self.deeper(|p| p.index(d))?;
        }
        self.s.deepest_expr = self.s.deepest_expr.max(before);
        Ok(e)
    }

    /// after `d[`
    fn index(&mut self, d: Bytes) -> P<E> {
        let a = if self.is("..") {
            Int::Const(0)
        } else {
            self.int()?
        };
        if self.eat("]") {
            let w = Width {
                bytes: 1,
                big: false,
                signed: false,
            };
            return Ok(E::I(read(w, d, a)));
        }
        self.want("..")?;
        let end = if self.is("]") {
            End::Open
        } else if self.eat("+") {
            End::Len(self.int()?.into())
        } else {
            End::At(self.int()?.into())
        };
        self.want("]")?;
        Ok(E::B(Bytes::Slice(d.into(), a.into(), end)))
    }

    fn constant(&mut self, b: Vec<u8>) -> P<Bytes> {
        if let Some(i) = self.consts.iter().position(|c| **c == *b) {
            return Ok(Bytes::Const(i as u32));
        }
        self.consts.push(b.into());
        Ok(Bytes::Const(self.consts.len() as u32 - 1))
    }

    fn atom(&mut self) -> P<E> {
        self.s.cost += 1;
        let t = self.next();
        match t {
            Tok::Int(n) => Ok(E::I(Int::Const(n))),
            Tok::Str(s) => Ok(E::B(self.constant(s)?)),
            Tok::Format(ps) => self.format(ps),
            Tok::S("(") => {
                let e = self.deeper(Self::expr)?;
                self.want(")")?;
                Ok(e)
            }
            Tok::Id(w) => self.name(&w),
            t => {
                self.i -= 1;
                self.fail(format!("une valeur est attendue, {} trouvé", show(&t)))
            }
        }
    }

    fn format(&mut self, ps: Vec<Piece>) -> P<E> {
        let mut out = Vec::new();
        for p in ps {
            match p {
                Piece::Lit(b) => out.push(Part::Lit(b)),
                Piece::Code(toks, fmt) => {
                    // the piece's tokens, read by the same parser with the same names
                    let (t, i) = (
                        std::mem::replace(&mut self.t, toks),
                        std::mem::replace(&mut self.i, 0),
                    );
                    let e = self.deeper(Self::expr);
                    let whole = *self.peek() == Tok::End;
                    let line = self.line();
                    self.t = t;
                    self.i = i;
                    let e = e?;
                    if !whole {
                        return err(line, "une seule valeur par accolades");
                    }
                    out.push(match (e, fmt) {
                        (E::I(_), Fmt::Bytes) => {
                            return err(
                                line,
                                "« :hex » s'écrit pour des octets, « :x » pour un nombre",
                            );
                        }
                        (E::B(_), Fmt::Hex { .. }) => {
                            return err(
                                line,
                                "« :x » s'écrit pour un nombre, « :hex » pour des octets",
                            );
                        }
                        (E::I(e), f) => Part::Int(e, f),
                        (E::B(e), f) => Part::Bytes(e, f),
                    });
                }
            }
        }
        Ok(E::B(Bytes::Text(out)))
    }

    fn call(&mut self, w: &str) -> P<(u16, Vec<Arg>, Option<Ty>)> {
        let (index, params, ret) = match self.sigs.get(w) {
            Some(s) => (s.index, s.params.clone(), s.ret),
            None => return self.fail(format!("fonction inconnue : « {w} »")),
        };
        self.want("(")?;
        let mut args = Vec::new();
        for (i, p) in params.iter().enumerate() {
            if i > 0 {
                self.want(",")?;
            }
            args.push(self.deeper(|q| {
                Ok(match p {
                    Ty::Int => Arg::Int(q.int()?),
                    Ty::Bytes => Arg::Bytes(q.bytes()?),
                })
            })?);
        }
        self.want(")")?;
        self.s.calls.push(index);
        self.s.cost += 4;
        Ok((index, args, ret))
    }

    fn name(&mut self, w: &str) -> P<E> {
        if !self.is("(") {
            if let Some((_, n)) = STAGES.iter().find(|(s, _)| *s == w) {
                return Ok(E::I(Int::Const(*n)));
            }
            match w {
                "true" => return Ok(E::I(Int::Const(1))),
                "false" => return Ok(E::I(Int::Const(0))),
                _ => {}
            }
            if let Some(i) = self.files.iter().position(|f| f == w) {
                return Ok(E::B(Bytes::File(i as u16)));
            }
            return match self.find(w) {
                Some((Kind::Int, s)) => Ok(E::I(Int::Var(s))),
                Some((Kind::Bytes, s)) => Ok(E::B(Bytes::Var(s))),
                Some((Kind::Buf, s)) if self.is("[") => {
                    self.i += 1;
                    let at = self.deeper(Self::int)?;
                    self.want("]")?;
                    let one = Width {
                        bytes: 1,
                        big: false,
                        signed: false,
                    };
                    Ok(E::I(Int::ReadBuf(one, s, at.into())))
                }
                Some((Kind::Buf, _)) => self.fail(format!(
                    "« {w} » est un tampon : done({w}) en prend les octets"
                )),
                None => {
                    self.i -= 1;
                    self.fail(format!("nom inconnu : « {w} »"))
                }
            };
        }
        if self.sigs.contains_key(w) {
            let (index, args, ret) = self.call(w)?;
            return match ret {
                Some(Ty::Int) => Ok(E::I(Int::Call(index, args))),
                Some(Ty::Bytes) => Ok(E::B(Bytes::Call(index, args))),
                None => self.fail(format!("« {w} » ne rend rien")),
            };
        }
        self.want("(")?;
        let e = self.deeper(|p| p.builtin(w))?;
        self.want(")")?;
        Ok(e)
    }

    fn is_buffer(&self) -> Option<u16> {
        match self.peek() {
            Tok::Id(n) => match self.find(n) {
                Some((Kind::Buf, s)) => Some(s),
                _ => None,
            },
            _ => None,
        }
    }

    /// a built-in function, after its parenthesis
    fn builtin(&mut self, w: &str) -> P<E> {
        if let Some(wd) = width(w) {
            if let Some(o) = self.is_buffer() {
                self.i += 1;
                self.want(",")?;
                return Ok(E::I(Int::ReadBuf(wd, o, self.int()?.into())));
            }
            let d = self.bytes()?;
            self.want(",")?;
            return Ok(E::I(read(wd, d, self.int()?)));
        }
        if let Some((_, op)) = [("min", Op::Min), ("max", Op::Max), ("align", Op::Align)]
            .into_iter()
            .find(|(n, _)| *n == w)
        {
            let a = self.int()?;
            self.want(",")?;
            return Ok(E::I(Int::Op(op, a.into(), self.int()?.into())));
        }
        match w {
            "used" => return Ok(E::I(Int::Used)),
            "done" => return Ok(E::B(Bytes::Done(self.buffer()?))),
            "len" => {
                if let Some(o) = self.is_buffer() {
                    self.i += 1;
                    return Ok(E::I(Int::LenBuf(o)));
                }
            }
            "unpack" | "unpack_max" | "unpack_head" => {
                let names = self.text()?;
                let mut codecs = Vec::new();
                for n in String::from_utf8_lossy(&names).split('|') {
                    match Codec::ALL.iter().find(|(c, _)| *c == n.trim()) {
                        Some((_, c)) => codecs.push(*c),
                        None => {
                            let all: Vec<&str> = Codec::ALL.iter().map(|c| c.0).collect();
                            return self.fail(format!(
                                "décompresseur inconnu : « {} » ({})",
                                n.trim(),
                                all.join(", ")
                            ));
                        }
                    }
                }
                self.want(",")?;
                let from = self.bytes()?;
                self.want(",")?;
                let size = self.int()?;
                self.s.cost += 16;
                return Ok(E::B(Bytes::Unpack {
                    codecs,
                    from: from.into(),
                    size: size.into(),
                    how: match w {
                        "unpack" => Size::Exact,
                        "unpack_max" => Size::AtMost,
                        _ => Size::Head,
                    },
                }));
            }
            _ => {}
        }
        if !builtin(w) {
            return self.fail(format!("fonction inconnue : « {w} »"));
        }
        let d: BBytes = self.bytes()?.into();
        Ok(match w {
            "len" => E::I(Int::Len(d)),
            "crc32" => E::I(Int::Crc32(d)),
            "fnv1a" => E::I(Int::Fnv1a(d)),
            "number" => E::I(Int::Number(d)),
            "load" => E::B(Bytes::Load(d)),
            "lower" => E::B(Bytes::Lower(d)),
            _ => {
                self.want(",")?;
                match w {
                    "starts" => E::I(Int::Starts(d, self.bytes()?.into())),
                    "ends" => E::I(Int::Ends(d, self.bytes()?.into())),
                    "stage" => E::I(Int::Stage(d, self.bytes()?.into())),
                    "find" => {
                        let n = self.bytes()?.into();
                        let from = if self.eat(",") {
                            Some(self.int()?.into())
                        } else {
                            None
                        };
                        E::I(Int::Find(d, n, from))
                    }
                    "zstr" => E::B(Bytes::Zstr(d, self.int()?.into())),
                    "has" | "clip" => {
                        let a = self.int()?.into();
                        self.want(",")?;
                        let n = self.int()?.into();
                        if w == "has" {
                            E::I(Int::Has(d, a, n))
                        } else {
                            E::B(Bytes::Clip(d, a, n))
                        }
                    }
                    "xor" => E::B(Bytes::Crypt(Crypt::Xor, d, self.bytes()?.into(), None)),
                    "aes_ecb" => E::B(Bytes::Crypt(Crypt::AesEcb, d, self.bytes()?.into(), None)),
                    "aes_cbc" => {
                        let key = self.bytes()?.into();
                        self.want(",")?;
                        let iv = self.bytes()?.into();
                        E::B(Bytes::Crypt(Crypt::AesCbc, d, key, Some(iv)))
                    }
                    _ => return self.fail(format!("fonction inconnue : « {w} »")),
                }
            }
        })
    }
}

/// the functions of the language (a variable or a function of a reader cannot take their names)
fn builtin(w: &str) -> bool {
    width(w).is_some()
        || matches!(
            w,
            "min"
                | "max"
                | "align"
                | "used"
                | "done"
                | "len"
                | "unpack"
                | "unpack_max"
                | "unpack_head"
                | "crc32"
                | "fnv1a"
                | "number"
                | "load"
                | "lower"
                | "starts"
                | "ends"
                | "stage"
                | "find"
                | "zstr"
                | "has"
                | "clip"
                | "xor"
                | "aes_ecb"
                | "aes_cbc"
        )
}

fn read(w: Width, d: Bytes, at: Int) -> Int {
    match d {
        Bytes::Var(s) => Int::ReadVar(w, s, at.into()),
        d => Int::Read(w, d.into(), at.into()),
    }
}

pub(crate) fn valid_name(n: &str) -> bool {
    (1..=32).contains(&n.len())
        && n.bytes()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'-')
        && n.as_bytes()[0].is_ascii_lowercase()
        && !n.ends_with('-')
}

fn always_returns(b: &Block) -> bool {
    b.last().is_some_and(|s| match &s.kind {
        Do::Return(_) | Do::Fail(_) | Do::Stop | Do::Skip => true,
        Do::If(_, a, b) => always_returns(a) && always_returns(b),
        _ => false,
    })
}

/// does a statement before the last give a shader?
fn emits_before_last(main: &Block, funcs: &[Func]) -> bool {
    fn arg(a: &Arg, f: &[Func]) -> bool {
        match a {
            Arg::Int(i) => int(i, f),
            Arg::Bytes(b) => bytes(b, f),
        }
    }
    fn called(i: u16, args: &[Arg], f: &[Func]) -> bool {
        f[i as usize].emits || args.iter().any(|a| arg(a, f))
    }
    fn int(e: &Int, f: &[Func]) -> bool {
        match e {
            Int::Const(_) | Int::Var(_) | Int::OpVar(..) | Int::LenBuf(_) | Int::Used => false,
            Int::Op(_, a, b) | Int::AndThen(a, b) | Int::OrElse(a, b) => int(a, f) || int(b, f),
            Int::Neg(a) | Int::Not(a) | Int::ReadVar(_, _, a) | Int::ReadBuf(_, _, a) => int(a, f),
            Int::Len(b) | Int::Number(b) | Int::Crc32(b) | Int::Fnv1a(b) => bytes(b, f),
            Int::Read(_, b, a) => bytes(b, f) || int(a, f),
            Int::Same(a, b) | Int::Starts(a, b) | Int::Ends(a, b) | Int::Stage(a, b) => {
                bytes(a, f) || bytes(b, f)
            }
            Int::Find(a, b, c) => {
                bytes(a, f) || bytes(b, f) || c.as_ref().is_some_and(|c| int(c, f))
            }
            Int::Has(a, b, c) => bytes(a, f) || int(b, f) || int(c, f),
            Int::Call(i, a) => called(*i, a, f),
        }
    }
    fn bytes(e: &Bytes, f: &[Func]) -> bool {
        match e {
            Bytes::Const(_) | Bytes::File(_) | Bytes::Var(_) | Bytes::Done(_) => false,
            Bytes::Slice(d, a, e) => {
                bytes(d, f)
                    || int(a, f)
                    || match e {
                        End::Open => false,
                        End::At(x) | End::Len(x) => int(x, f),
                    }
            }
            Bytes::Clip(d, a, b) => bytes(d, f) || int(a, f) || int(b, f),
            Bytes::Load(d) | Bytes::Lower(d) => bytes(d, f),
            Bytes::Zstr(d, a) => bytes(d, f) || int(a, f),
            Bytes::Text(ps) => ps.iter().any(|p| match p {
                Part::Lit(_) => false,
                Part::Int(i, _) => int(i, f),
                Part::Bytes(b, _) => bytes(b, f),
            }),
            Bytes::Unpack { from, size, .. } => bytes(from, f) || int(size, f),
            Bytes::Crypt(_, a, b, c) => {
                bytes(a, f) || bytes(b, f) || c.as_ref().is_some_and(|c| bytes(c, f))
            }
            Bytes::Call(i, a) => called(*i, a, f),
        }
    }
    fn stmt(s: &Stmt, f: &[Func]) -> bool {
        let any = |b: &Block| b.iter().any(|s| stmt(s, f));
        match &s.kind {
            Do::Scan(..) | Do::Shader { .. } => true,
            Do::Int(_, e) | Do::Buf(_, e) | Do::Push(_, e) | Do::PutInt(_, _, e) => int(e, f),
            Do::Bytes(_, e) | Do::Fail(e) | Do::Log(e) | Do::Append(_, e) => bytes(e, f),
            Do::If(c, a, b) => int(c, f) || any(a) || any(b),
            Do::While(c, b) => int(c, f) || any(b),
            Do::For { from, to, body, .. } => int(from, f) || int(to, f) || any(body),
            Do::Break | Do::Continue | Do::Stop | Do::Skip => false,
            Do::Need(c, w) => int(c, f) || w.as_ref().is_some_and(|w| bytes(w, f)),
            Do::Try(a, b) => any(a) || any(b),
            Do::Return(a) => a.as_ref().is_some_and(|a| arg(a, f)),
            Do::Call(i, a) => called(*i, a, f),
            Do::Set(_, a, b) | Do::Fill(_, a, b) | Do::Copy(_, a, b) => int(a, f) || int(b, f),
        }
    }
    let n = main.len().saturating_sub(1);
    main[..n].iter().any(|s| stmt(s, funcs))
}

fn show(t: &Tok) -> String {
    match t {
        Tok::Id(x) => format!("« {x} »"),
        Tok::Int(n) => format!("« {n} »"),
        Tok::Str(_) | Tok::Format(_) => "un texte".into(),
        Tok::S(s) => format!("« {s} »"),
        Tok::End => "la fin".into(),
    }
}

impl From<SyntaxError> for String {
    fn from(e: SyntaxError) -> String {
        e.to_string()
    }
}
