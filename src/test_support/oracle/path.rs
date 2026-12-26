//! Path patterns of every form that the grammar has (rmp #594): their
//! trees, their text, and the static rules that a generated or a shrunk one
//! must keep. [`super::path_eval`] matches them.

use std::collections::{BTreeMap, BTreeSet};

use super::ast::{Element, Expr, Label, Path, Printer, Quant, Select, Text, label, quantifier};

/// A path mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Mode {
    Walk,
    Trail,
    Simple,
    Acyclic,
}

impl Mode {
    fn text(self) -> &'static str {
        match self {
            Mode::Walk => "WALK",
            Mode::Trail => "TRAIL",
            Mode::Simple => "SIMPLE",
            Mode::Acyclic => "ACYCLIC",
        }
    }
}

/// A path pattern prefix: a path mode, a path search, or both, and the word
/// `PATH` or `PATHS`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub(crate) struct Prefix {
    pub(crate) select: Option<Select>,
    pub(crate) mode: Option<Mode>,
    pub(crate) noun: Option<bool>,
}

impl Prefix {
    /// Whether it says nothing: the noun alone is no prefix.
    pub(crate) fn none(&self) -> bool {
        self.select.is_none() && self.mode.is_none()
    }

    /// Whether it chooses among the paths between two nodes.
    pub(crate) fn selective(&self) -> bool {
        !matches!(self.select, None | Some(Select::All))
    }

    /// Whether it lets a walk repeat edges and nodes.
    pub(crate) fn walk(&self) -> bool {
        matches!(self.mode, None | Some(Mode::Walk))
    }

    pub(crate) fn text(&self) -> String {
        if self.none() {
            return String::new();
        }
        let (before, after) = match self.select {
            None => (String::new(), ""),
            Some(Select::All) => ("ALL ".to_owned(), ""),
            Some(Select::Any(1)) => ("ANY ".to_owned(), ""),
            Some(Select::Any(k)) => (format!("ANY {k} "), ""),
            Some(Select::AnyShortest) => ("ANY SHORTEST ".to_owned(), ""),
            Some(Select::AllShortest) => ("ALL SHORTEST ".to_owned(), ""),
            Some(Select::Shortest(k)) => (format!("SHORTEST {k} "), ""),
            Some(Select::Groups(1)) => ("SHORTEST ".to_owned(), "GROUP "),
            Some(Select::Groups(k)) => (format!("SHORTEST {k} "), "GROUPS "),
        };
        let mode = self
            .mode
            .map_or(String::new(), |m| format!("{} ", m.text()));
        let noun = match self.noun {
            None => "",
            Some(false) => "PATH ",
            Some(true) => "PATHS ",
        };
        format!("{before}{mode}{noun}{after}")
    }

    fn features(&self, add: &mut dyn FnMut(&str)) {
        match self.select {
            None => {}
            Some(s) => {
                add("G005");
                add(match s {
                    Select::All => "G015",
                    Select::Any(_) => "G016",
                    Select::AllShortest => "G017",
                    Select::AnyShortest => "G018",
                    Select::Shortest(_) => "G019",
                    Select::Groups(_) => "G020",
                });
            }
        }
        if let Some(m) = self.mode {
            add(mode_code(m));
        }
        if !self.none() && self.noun.is_some() {
            add("G014");
        }
    }
}

fn mode_code(m: Mode) -> &'static str {
    match m {
        Mode::Walk => "G010",
        Mode::Trail => "G011",
        Mode::Simple => "G012",
        Mode::Acyclic => "G013",
    }
}

/// What a `MATCH` says of all of its path patterns.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub(crate) struct Rules {
    /// `REPEATABLE ELEMENTS`, or `DIFFERENT EDGES`, which is the default.
    pub(crate) repeatable: Option<bool>,
    pub(crate) keep: Option<Prefix>,
    /// `YIELD` of these variables only.
    pub(crate) only: Option<Vec<String>>,
}

impl Rules {
    /// The text before and after the path patterns.
    pub(crate) fn text(&self) -> (&'static str, String) {
        let mode = match self.repeatable {
            None => "",
            Some(true) => "REPEATABLE ELEMENTS ",
            Some(false) => "DIFFERENT EDGES ",
        };
        let keep = (self.keep.as_ref()).map_or(String::new(), |k| format!(" KEEP {}", k.text()));
        (mode, keep.trim_end().to_owned())
    }

    /// Whether two edge patterns may match one edge.
    pub(crate) fn repeats(&self) -> bool {
        self.repeatable == Some(true)
    }

    /// The prefix that `p` has, its own or that of the `KEEP` clause.
    pub(crate) fn prefix(&self, p: &Path) -> Prefix {
        let own = match &p.rich {
            Some(rich) => rich.0.clone(),
            None => Prefix {
                select: p.select,
                ..Prefix::default()
            },
        };
        match &self.keep {
            Some(k) if own.none() => k.clone(),
            _ => own,
        }
    }

    pub(super) fn features(&self, paths: &[Path], add: &mut dyn FnMut(&str)) {
        match self.repeatable {
            None => {}
            Some(true) => add("G003"),
            Some(false) => add("G002"),
        }
        if let Some(k) = &self.keep {
            add(if k.select.is_some() { "G007" } else { "G006" });
            k.features(add);
        }
        if self.only.is_some() {
            add("GQ19");
        }
        for p in paths {
            if let Some(rich) = &p.rich {
                rich.0.features(add);
                rich.1.features(false, add);
            }
        }
    }
}

/// The directions in which an edge pattern takes an edge: against it, along
/// it, and an undirected one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Way {
    pub(crate) left: bool,
    pub(crate) none: bool,
    pub(crate) right: bool,
}

impl Way {
    const fn new(left: bool, none: bool, right: bool) -> Way {
        Way { left, none, right }
    }

    pub(crate) const RIGHT: Way = Way::new(false, false, true);
    pub(crate) const LEFT: Way = Way::new(true, false, false);
    pub(crate) const ANY: Way = Way::new(true, true, true);
    pub(crate) const EITHER: Way = Way::new(true, false, true);
    pub(crate) const ALL: [Way; 7] = [
        Way::RIGHT,
        Way::LEFT,
        Way::ANY,
        Way::EITHER,
        Way::new(false, true, false),
        Way::new(true, true, false),
        Way::new(false, true, true),
    ];

    /// The text before and after the brackets of a full edge pattern.
    fn brackets(self) -> (&'static str, &'static str) {
        match (self.left, self.none, self.right) {
            (true, false, false) => ("<-", "-"),
            (false, true, false) => ("~", "~"),
            (false, false, true) => ("-", "->"),
            (true, true, false) => ("<~", "~"),
            (false, true, true) => ("~", "~>"),
            (true, false, true) => ("<-", "->"),
            _ => ("-", "-"),
        }
    }

    fn short(self) -> &'static str {
        match (self.left, self.none, self.right) {
            (true, false, false) => "<-",
            (false, true, false) => "~",
            (false, false, true) => "->",
            (true, true, false) => "<~",
            (false, true, true) => "~>",
            (true, false, true) => "<->",
            _ => "-",
        }
    }

    /// The text before and after a part of a simplified path pattern whose
    /// direction it overrides.
    fn around(self) -> (&'static str, &'static str) {
        match (self.left, self.none, self.right) {
            (true, false, false) => ("<", ""),
            (false, true, false) => ("~", ""),
            (false, false, true) => ("", ">"),
            (true, true, false) => ("<~", ""),
            (false, true, true) => ("~", ">"),
            (true, false, true) => ("<", ">"),
            _ => ("-", ""),
        }
    }

    fn undirected(self) -> bool {
        self.none && !(self.left && self.right)
    }
}

/// The contents of a simplified path pattern.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Short {
    Label(Label),
    Concat(Vec<Short>),
    /// `|`, or `|+|` when set.
    Union(bool, Vec<Short>),
    Quant(Box<Short>, Quant),
    Opt(Box<Short>),
    Turned(Way, Box<Short>),
}

/// A path pattern expression.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Pat {
    Node(Element),
    /// An edge pattern, abbreviated when set and nothing is in it.
    Edge(Element, Way, bool),
    Concat(Vec<Pat>),
    /// `|`, or `|+|` when set.
    Union(bool, Vec<Pat>),
    Quant(Box<Pat>, Quant),
    Opt(Box<Pat>),
    Group {
        var: Option<String>,
        mode: Option<Mode>,
        body: Box<Pat>,
        cond: Option<Expr>,
    },
    Simplified(Way, Short),
}

/// How deep the parts of a simplified pattern bind.
fn short(s: &Short, tight: bool) -> String {
    let text = match s {
        Short::Label(l @ (Label::And(..) | Label::Or(..))) => return format!("({})", label(l)),
        Short::Label(l) => return label(l),
        Short::Concat(xs) => {
            let xs: Vec<String> = xs.iter().map(|x| short(x, true)).collect();
            xs.join(" ")
        }
        Short::Union(multiset, xs) => {
            let xs: Vec<String> = xs.iter().map(|x| short(x, true)).collect();
            xs.join(if *multiset { " |+| " } else { " | " })
        }
        Short::Quant(x, q) => format!("({}){}", short(x, false), quantifier(*q)),
        Short::Opt(x) => format!("({})?", short(x, false)),
        Short::Turned(w, x) => {
            let (a, b) = w.around();
            format!("{a}({}){b}", short(x, false))
        }
    };
    if tight && matches!(s, Short::Concat(_) | Short::Union(..)) {
        format!("({text})")
    } else {
        text
    }
}

impl Short {
    /// The path pattern that it stands for, its labels in the direction `w`.
    fn full(&self, w: Way) -> Pat {
        let each = |xs: &[Short]| xs.iter().map(|x| x.full(w)).collect();
        match self {
            Short::Label(l) => Pat::Edge(
                Element {
                    label: Some(l.clone()),
                    ..Element::default()
                },
                w,
                false,
            ),
            Short::Concat(xs) => Pat::Concat(each(xs)),
            Short::Union(multiset, xs) => Pat::Union(*multiset, each(xs)),
            Short::Quant(x, q) => Pat::Quant(Box::new(x.full(w)), *q),
            Short::Opt(x) => Pat::Opt(Box::new(x.full(w))),
            Short::Turned(w, x) => x.full(*w),
        }
    }

    fn features(&self, add: &mut dyn FnMut(&str)) {
        match self {
            Short::Label(_) => {}
            Short::Concat(xs) => xs.iter().for_each(|x| x.features(add)),
            Short::Union(m, xs) => {
                add(if *m { "simplified |+|" } else { "simplified |" });
                xs.iter().for_each(|x| x.features(add));
            }
            Short::Quant(x, _) => {
                add("simplified quantifier");
                x.features(add);
            }
            Short::Opt(x) => {
                add("simplified ?");
                x.features(add);
            }
            Short::Turned(w, x) => {
                add(if w.undirected() || *w == Way::EITHER {
                    "G081"
                } else {
                    "G082"
                });
                x.features(add);
            }
        }
    }
}

impl Printer {
    /// The text of `p`; `tight`: as a part of a concatenation or under a
    /// quantifier.
    pub(super) fn pat(&mut self, p: &Pat, tight: bool) -> Text {
        Ok(match p {
            Pat::Node(e) => format!("({})", self.element(e)?),
            Pat::Edge(e, w, true) if *e == Element::default() => w.short().to_owned(),
            Pat::Edge(e, w, _) => {
                let (a, b) = w.brackets();
                format!("{a}[{}]{b}", self.element(e)?)
            }
            Pat::Concat(xs) => {
                let mut out = Vec::new();
                for x in xs {
                    out.push(self.pat(x, true)?);
                }
                let text = out.join(" ");
                if tight { format!("({text})") } else { text }
            }
            Pat::Union(multiset, xs) => {
                let mut out = Vec::new();
                for x in xs {
                    // A concatenation binds tighter than a union.
                    let concat = matches!(x, Pat::Concat(_));
                    out.push(self.pat(x, !concat)?);
                }
                let text = out.join(if *multiset { " |+| " } else { " | " });
                if tight { format!("({text})") } else { text }
            }
            Pat::Quant(x, q) => format!("{}{}", self.factor(x)?, quantifier(*q)),
            Pat::Opt(x) => format!("{}?", self.factor(x)?),
            Pat::Group {
                var,
                mode,
                body,
                cond,
            } => {
                let var = (var.as_ref()).map_or(String::new(), |v| format!("{v} = "));
                let mode = mode.map_or(String::new(), |m| format!("{} ", m.text()));
                let body = self.pat(body, false)?;
                let cond = match cond {
                    Some(c) => format!(" WHERE {}", self.expr(c)?),
                    None => String::new(),
                };
                format!("({var}{mode}{body}{cond})")
            }
            Pat::Simplified(w, s) => {
                let (a, b) = w.brackets();
                format!("{a}/{}/{b}", short(s, false))
            }
        })
    }

    /// The text of `p` before a quantifier or a question mark.
    fn factor(&mut self, p: &Pat) -> Text {
        match p {
            Pat::Edge(..) | Pat::Group { .. } | Pat::Simplified(..) => self.pat(p, true),
            // `((a))` is a node pattern in parentheses.
            _ => Ok(format!("({})", self.pat(p, false)?)),
        }
    }
}

/// The kind of a variable of a path pattern.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Kind {
    Node,
    Edge,
    Path,
}

/// How many values a variable has in one match: one, one or none, or a list
/// with so many levels.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Degree {
    One,
    Maybe,
    Many(u32),
}

pub(crate) type Decls = BTreeMap<String, (Kind, Degree)>;

impl Pat {
    /// The parts of the pattern.
    pub(crate) fn parts(&self) -> Vec<&Pat> {
        match self {
            Pat::Node(_) | Pat::Edge(..) | Pat::Simplified(..) => vec![],
            Pat::Concat(xs) | Pat::Union(_, xs) => xs.iter().collect(),
            Pat::Quant(x, _) | Pat::Opt(x) | Pat::Group { body: x, .. } => vec![x],
        }
    }

    pub(crate) fn parts_mut(&mut self) -> Vec<&mut Pat> {
        match self {
            Pat::Node(_) | Pat::Edge(..) | Pat::Simplified(..) => vec![],
            Pat::Concat(xs) | Pat::Union(_, xs) => xs.iter_mut().collect(),
            Pat::Quant(x, _) | Pat::Opt(x) | Pat::Group { body: x, .. } => vec![x],
        }
    }

    /// The full pattern that this one stands for.
    pub(crate) fn full(&self) -> Pat {
        let mut out = match self {
            Pat::Simplified(w, s) => s.full(*w),
            p => p.clone(),
        };
        for p in out.parts_mut() {
            *p = p.full();
        }
        out
    }

    pub(crate) fn elements_mut(&mut self) -> Vec<&mut Element> {
        match self {
            Pat::Node(e) | Pat::Edge(e, ..) => vec![e],
            p => (p.parts_mut().into_iter())
                .flat_map(Pat::elements_mut)
                .collect(),
        }
    }

    pub(crate) fn exprs_mut(&mut self) -> Vec<&mut Expr> {
        match self {
            Pat::Node(e) | Pat::Edge(e, ..) => e.exprs_mut(),
            Pat::Group { body, cond, .. } => body.exprs_mut().into_iter().chain(cond).collect(),
            p => (p.parts_mut().into_iter())
                .flat_map(Pat::exprs_mut)
                .collect(),
        }
    }

    /// The variables that the pattern declares, `None` when it breaks a rule
    /// of the declarations; `edges`: one edge may be matched twice.
    pub(crate) fn decls(&self, edges: bool) -> Option<Decls> {
        let own = |v: &Option<String>, kind| {
            let v = v.iter().map(|v| (v.clone(), (kind, Degree::One)));
            Some(v.collect::<Decls>())
        };
        match self {
            Pat::Simplified(..) => Some(Decls::new()),
            Pat::Node(e) => own(&e.var, Kind::Node),
            Pat::Edge(e, ..) => own(&e.var, Kind::Edge),
            Pat::Concat(xs) => {
                let mut all = Decls::new();
                for x in xs {
                    for (v, d) in x.decls(edges)? {
                        match all.get(&v) {
                            None => {}
                            // Two singletons are an equality.
                            Some(b) if *b == d && joins(d, edges) => {}
                            Some(_) => return None,
                        }
                        all.insert(v, d);
                    }
                }
                Some(all)
            }
            Pat::Union(_, xs) => {
                let xs: Vec<Decls> = xs.iter().map(|x| x.decls(edges)).collect::<Option<_>>()?;
                let mut all = Decls::new();
                for (v, (kind, degree)) in xs.iter().flatten() {
                    let mut out = *degree;
                    for other in &xs {
                        out = match (out, other.get(v)) {
                            (_, Some((k, _))) if k != kind => return None,
                            (Degree::Many(n), Some((_, Degree::Many(m)))) if n == *m => out,
                            (Degree::Many(_), None) => out,
                            (Degree::Many(_), _) | (_, Some((_, Degree::Many(_)))) => return None,
                            (Degree::One, Some((_, Degree::One))) => Degree::One,
                            _ => Degree::Maybe,
                        };
                    }
                    all.insert(v.clone(), (*kind, out));
                }
                Some(all)
            }
            Pat::Opt(x) => Some(
                (x.decls(edges)?.into_iter())
                    .map(|(v, (k, d))| (v, (k, if d == Degree::One { Degree::Maybe } else { d })))
                    .collect(),
            ),
            Pat::Quant(x, _) => Some(
                (x.decls(edges)?.into_iter())
                    .map(|(v, (k, d))| match d {
                        Degree::Many(n) => (v, (k, Degree::Many(n + 1))),
                        _ => (v, (k, Degree::Many(1))),
                    })
                    .collect(),
            ),
            Pat::Group { var, body, .. } => {
                let mut all = body.decls(edges)?;
                if let Some(v) = var
                    && all.insert(v.clone(), (Kind::Path, Degree::One)).is_some()
                {
                    return None;
                }
                Some(all)
            }
        }
    }

    /// The variables bound in every match of the pattern.
    pub(crate) fn definite(&self) -> BTreeSet<String> {
        let all = self.decls(true).unwrap_or_default();
        (all.into_iter())
            .filter(|(_, (_, d))| *d != Degree::Maybe)
            .map(|(v, _)| v)
            .collect()
    }

    /// The fewest edges of a match.
    pub(crate) fn shortest(&self) -> u32 {
        match self {
            Pat::Node(_) | Pat::Opt(_) => 0,
            Pat::Edge(..) => 1,
            Pat::Concat(xs) => xs.iter().map(Pat::shortest).fold(0, u32::saturating_add),
            Pat::Union(_, xs) => xs.iter().map(Pat::shortest).min().unwrap_or(0),
            Pat::Quant(x, q) => x.shortest().saturating_mul(q.min),
            Pat::Group { body, .. } => body.shortest(),
            Pat::Simplified(..) => self.full().shortest(),
        }
    }

    /// The fewest edges of a match that takes the longest way through every
    /// union and enters every optional part.
    pub(crate) fn through(&self) -> u32 {
        match self {
            Pat::Node(_) => 0,
            Pat::Edge(..) => 1,
            Pat::Concat(xs) => xs.iter().map(Pat::through).sum(),
            Pat::Union(_, xs) => xs.iter().map(Pat::through).max().unwrap_or(0),
            Pat::Quant(x, q) => x.through() * q.min.max(1),
            Pat::Opt(x) | Pat::Group { body: x, .. } => x.through(),
            Pat::Simplified(..) => self.full().through(),
        }
    }

    /// The most edges of a match, `u32::MAX` for no bound.
    pub(crate) fn longest(&self) -> u32 {
        self.length(&|_| u32::MAX)
    }

    /// The most edges of a match whose unbounded quantifiers take the
    /// iterations that `open` gives.
    pub(crate) fn length(&self, open: &dyn Fn(&Quant) -> u32) -> u32 {
        let of = |x: &Pat| x.length(open);
        match self {
            Pat::Node(_) => 0,
            Pat::Edge(..) => 1,
            Pat::Concat(xs) => xs.iter().map(of).fold(0, u32::saturating_add),
            Pat::Union(_, xs) => xs.iter().map(of).max().unwrap_or(0),
            Pat::Quant(x, q) => of(x).saturating_mul(q.max.unwrap_or_else(|| open(q))),
            Pat::Opt(x) | Pat::Group { body: x, .. } => of(x),
            Pat::Simplified(..) => self.full().length(open),
        }
    }

    /// Whether a walk may be of any length: an unbounded quantifier outside
    /// every restrictive path mode.
    pub(crate) fn endless(&self) -> bool {
        match self {
            Pat::Quant(x, q) => q.max.is_none() || x.endless(),
            Pat::Group {
                mode: Some(Mode::Trail | Mode::Simple | Mode::Acyclic),
                ..
            } => false,
            Pat::Simplified(..) => self.full().endless(),
            p => p.parts().into_iter().any(Pat::endless),
        }
    }

    /// Whether a match is one with every other of its path, its variables
    /// and its operands of `|+|`: with a union, a question mark or a
    /// quantifier inside another (decision of rmp #572). `self` is full.
    pub(crate) fn merges(&self) -> bool {
        fn quantified(p: &Pat) -> bool {
            matches!(p, Pat::Quant(..)) || p.parts().into_iter().any(quantified)
        }
        match self {
            Pat::Union(..) | Pat::Opt(_) => true,
            Pat::Quant(x, _) => quantified(x) || x.merges(),
            p => p.parts().into_iter().any(Pat::merges),
        }
    }

    /// Whether every quantified part takes an edge in each iteration.
    pub(crate) fn proceeds(&self) -> bool {
        match self {
            Pat::Quant(x, _) => x.shortest() > 0 && x.proceeds(),
            Pat::Simplified(..) => self.full().proceeds(),
            p => p.parts().into_iter().all(Pat::proceeds),
        }
    }

    pub(super) fn features(&self, inside: bool, add: &mut dyn FnMut(&str)) {
        let varies = |xs: &[Pat]| {
            xs.iter()
                .any(|x| matches!(x, Pat::Quant(..) | Pat::Opt(_)) || x.shortest() != x.longest())
        };
        let element = |e: &Element, add: &mut dyn FnMut(&str)| {
            if let Some(c) = &e.cond {
                add("element WHERE");
                let mut other = false;
                c.walk(&mut |x| other |= matches!(x, Expr::Var(v) if Some(v) != e.var.as_ref()));
                if other {
                    add("G041");
                }
            }
        };
        match self {
            Pat::Node(e) => element(e, add),
            Pat::Edge(e, w, brief) => {
                if *brief && *e == Element::default() {
                    let basic = [Way::RIGHT, Way::LEFT, Way::ANY].contains(w);
                    add(if basic { "G044" } else { "G045" });
                }
                if w.undirected() {
                    add("GH02");
                } else if *w != Way::RIGHT {
                    add("G043");
                }
                element(e, add);
            }
            Pat::Concat(xs) => {
                let edge = |p: &Pat| matches!(p, Pat::Edge(..));
                for two in xs.windows(2) {
                    if matches!(two, [Pat::Node(_), Pat::Node(_)]) {
                        add("G046");
                    }
                    if two.iter().all(edge) {
                        add("G047");
                    }
                }
                if !inside && (xs.first().is_some_and(edge) || xs.last().is_some_and(edge)) {
                    add("G047");
                }
            }
            Pat::Union(multiset, xs) => {
                add(if *multiset { "G030" } else { "G032" });
                if varies(xs) {
                    add(if *multiset { "G031" } else { "G033" });
                }
            }
            Pat::Quant(x, q) => {
                add(match **x {
                    Pat::Edge(..) => "G036",
                    _ => "G035",
                });
                add(if q.max.is_some() { "G060" } else { "G061" });
                if inside {
                    add("nested quantifier");
                }
            }
            Pat::Opt(_) => add("G037"),
            Pat::Group {
                var, mode, cond, ..
            } => {
                add("G038");
                if var.is_some() {
                    add("G048");
                }
                if let Some(m) = mode {
                    add("G049");
                    add(mode_code(*m));
                }
                if cond.is_some() {
                    add("G050");
                }
            }
            Pat::Simplified(w, s) => {
                let basic = [Way::RIGHT, Way::LEFT, Way::ANY].contains(w);
                add(if basic { "G080" } else { "G039" });
                s.features(add);
            }
        }
        let inside = inside || matches!(self, Pat::Quant(..));
        for p in self.parts() {
            p.features(inside, add);
        }
    }

    /// The variables that the pattern declares.
    pub(crate) fn variables(&self) -> Vec<String> {
        let mut out = Vec::new();
        self.collect(&mut out);
        out
    }

    fn collect(&self, out: &mut Vec<String>) {
        match self {
            Pat::Node(e) | Pat::Edge(e, ..) => out.extend(e.var.clone()),
            Pat::Group { var, .. } => out.extend(var.clone()),
            _ => {}
        }
        self.parts().into_iter().for_each(|p| p.collect(out));
    }

    /// The patterns one step smaller.
    pub(crate) fn smaller(&self) -> Vec<Pat> {
        let mut out: Vec<Pat> = self.parts().into_iter().cloned().collect();
        match self {
            Pat::Simplified(..) => out.push(self.full()),
            Pat::Edge(e, _, true) if *e != Element::default() => {}
            Pat::Edge(e, w, brief) => {
                if *w != Way::RIGHT {
                    out.push(Pat::Edge(e.clone(), Way::RIGHT, *brief));
                }
            }
            Pat::Concat(xs) | Pat::Union(_, xs) if xs.len() > 1 => {
                for i in 0..xs.len() {
                    let mut xs = xs.clone();
                    xs.remove(i);
                    out.push(match self {
                        Pat::Union(m, _) => Pat::Union(*m, xs),
                        _ => Pat::Concat(xs),
                    });
                }
            }
            Pat::Quant(x, q) => {
                let mut with = |min, max| {
                    out.push(Pat::Quant(x.clone(), Quant { min, max }));
                };
                if q.min > 0 {
                    with(q.min - 1, q.max);
                }
                match q.max {
                    None => with(q.min, Some(q.min.max(1) + 1)),
                    Some(m) if m > 1 && m > q.min => with(q.min, Some(m - 1)),
                    _ => {}
                }
            }
            Pat::Group {
                var,
                mode,
                body,
                cond,
            } => {
                let mut with = |var: &Option<String>, mode: &Option<Mode>, cond: &Option<Expr>| {
                    out.push(Pat::Group {
                        var: var.clone(),
                        mode: *mode,
                        body: body.clone(),
                        cond: cond.clone(),
                    });
                };
                if var.is_some() {
                    with(&None, mode, cond);
                }
                if mode.is_some() {
                    with(var, &None, cond);
                }
                if cond.is_some() {
                    with(var, mode, &None);
                }
            }
            _ => {}
        }
        // One part smaller.
        for (i, p) in self.parts().into_iter().enumerate() {
            for q in p.smaller() {
                let mut x = self.clone();
                *x.parts_mut().remove(i) = q;
                out.push(x);
            }
        }
        out
    }
}

/// Whether a variable declared twice in a row of parts is an equality.
fn joins((kind, degree): (Kind, Degree), edges: bool) -> bool {
    degree == Degree::One && (kind == Kind::Node || kind == Kind::Edge && edges)
}
