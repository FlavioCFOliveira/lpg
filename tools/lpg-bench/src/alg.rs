//! The algorithm language and its tree (TS-30 Benchmark framework,
//! Algorithm files; rmp #114).
//!
//! Ported from Apache Lucene `lucene/benchmark/src/java/org/apache/lucene/
//! benchmark/byTask/utils/Algorithm.java` @ `3d903e3` (Apache-2.0,
//! Copyright The Apache Software Foundation), the state machine of its
//! constructor (`:48-307`): `{ }` serial, `[ ]` parallel, `"name"`, `: N`,
//! `: *`, `: Ns`, `: N : R`, `R/sec`, `R/min`, `>` (no child statistics),
//! `-Task` (count 0), `&` and `&N` (background), `Task(params)`, `#`
//! comments, and the collapse of redundant outer sequences (`:293-306`).
//! Lucene reads the text with `java.io.StreamTokenizer`; the tokenizer here
//! reproduces the token classes the grammar uses (words, numbers with an
//! optional sign, quoted names, single characters) and keeps each token's
//! file line, so that every error names its line.
//!
//! The tree is public and has builders: a program builds the same tree as
//! the file form (Lucene `programmatic/Sample.java`).

use std::fmt;

/// A parse error with its file line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AlgError {
    /// The 1-based line of the algorithm file.
    pub line: usize,
    /// What is wrong.
    pub message: String,
}

impl fmt::Display for AlgError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "line {}: {}", self.line, self.message)
    }
}

impl std::error::Error for AlgError {}

/// How many times a sequence runs its children.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Repeat {
    /// `: N`.
    Count(u64),
    /// `: *`: until a source is exhausted (`TaskSequence.REPEAT_EXHAUST`).
    Exhaust,
    /// `: Ns`: for N seconds.
    Seconds(f64),
}

/// A pacing rate: `: N : R`, `R/sec` or `R/min`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Rate {
    /// Runs per unit.
    pub count: u64,
    /// Whether the unit is a minute (else a second).
    pub per_minute: bool,
}

impl Rate {
    /// The interval between two scheduled starts, aimed at the average
    /// rate (`TaskSequence.java:239-247`), in nanoseconds.
    #[must_use]
    pub fn step_ns(self) -> u64 {
        let unit: u64 = if self.per_minute {
            60_000_000_000
        } else {
            1_000_000_000
        };
        unit / self.count.max(1)
    }
}

/// A leaf task of the tree.
#[derive(Debug, Clone, PartialEq)]
pub struct TaskNode {
    /// The command: the registered task name.
    pub name: String,
    /// The text between the parentheses of `Task(params)`, trimmed.
    pub params: Option<String>,
    /// The prefix of `RepSumByPref`, `RepSelectByPref` and
    /// `RepSumByPrefRound` (the word after the command).
    pub prefix: Option<String>,
    /// `-Task`: the record count is 0.
    pub disable_count: bool,
    /// `&` or `&N`: run in the background; N is recorded and has no
    /// effect (DECISION 1569 on rmp #113).
    pub background: Option<i64>,
    /// The file line of the command.
    pub line: usize,
}

impl TaskNode {
    /// A task named `name`.
    #[must_use]
    pub fn new(name: &str) -> TaskNode {
        TaskNode {
            name: name.to_owned(),
            params: None,
            prefix: None,
            disable_count: false,
            background: None,
            line: 0,
        }
    }

    /// With parameters.
    #[must_use]
    pub fn params(mut self, params: &str) -> TaskNode {
        self.params = Some(params.to_owned());
        self
    }

    /// With a report prefix.
    #[must_use]
    pub fn prefix(mut self, prefix: &str) -> TaskNode {
        self.prefix = Some(prefix.to_owned());
        self
    }

    /// Counting 0 records (`-Task`).
    #[must_use]
    pub fn no_count(mut self) -> TaskNode {
        self.disable_count = true;
        self
    }

    /// In the background (`&N`).
    #[must_use]
    pub fn background(mut self, priority: i64) -> TaskNode {
        self.background = Some(priority);
        self
    }

    /// The name in reports: `Name(params)` (`PerfTask.getName`).
    #[must_use]
    pub fn display_name(&self) -> String {
        match &self.params {
            Some(p) => format!("{}({p})", self.name),
            None => self.name.clone(),
        }
    }
}

/// A sequence of the tree.
#[derive(Debug, Clone, PartialEq)]
pub struct SeqNode {
    /// `"name"`, if given.
    pub name: Option<String>,
    /// `[ ]` rather than `{ }`.
    pub parallel: bool,
    /// The repetitions.
    pub repeat: Repeat,
    /// The pacing rate, if any.
    pub rate: Option<Rate>,
    /// `>`: no statistics for the children.
    pub no_child_stats: bool,
    /// `&` or `&N` after the sequence.
    pub background: Option<i64>,
    /// The children in order.
    pub children: Vec<Node>,
    /// The file line of the opening bracket.
    pub line: usize,
}

impl SeqNode {
    fn new(parallel: bool, name: Option<String>, line: usize) -> SeqNode {
        SeqNode {
            name,
            parallel,
            repeat: Repeat::Count(1),
            rate: None,
            no_child_stats: false,
            background: None,
            children: Vec::new(),
            line,
        }
    }

    /// An unnamed serial sequence.
    #[must_use]
    pub fn serial() -> SeqNode {
        SeqNode::new(false, None, 0)
    }

    /// An unnamed parallel sequence.
    #[must_use]
    pub fn parallel() -> SeqNode {
        SeqNode::new(true, None, 0)
    }

    /// Named.
    #[must_use]
    pub fn named(mut self, name: &str) -> SeqNode {
        self.name = Some(name.to_owned());
        self
    }

    /// With `repeat`.
    #[must_use]
    pub fn repeat(mut self, repeat: Repeat) -> SeqNode {
        self.repeat = repeat;
        self
    }

    /// Paced at `rate`.
    #[must_use]
    pub fn rate(mut self, count: u64, per_minute: bool) -> SeqNode {
        self.rate = Some(Rate { count, per_minute });
        self
    }

    /// Without child statistics (`>`).
    #[must_use]
    pub fn no_child_stats(mut self) -> SeqNode {
        self.no_child_stats = true;
        self
    }

    /// In the background (`&N`).
    #[must_use]
    pub fn background(mut self, priority: i64) -> SeqNode {
        self.background = Some(priority);
        self
    }

    /// With a child appended.
    #[must_use]
    pub fn child(mut self, node: impl Into<Node>) -> SeqNode {
        self.children.push(node.into());
        self
    }

    /// The name in reports (`TaskSequence.setSequenceName`): the name, or
    /// `Seq`/`Par`, then `_Exhaust` or `_N`, then `_R/sec` or `_R/min`,
    /// then `_Par` for a parallel sequence whose name lacks `par`.
    #[must_use]
    pub fn display_name(&self) -> String {
        let mut s = self
            .name
            .clone()
            .unwrap_or_else(|| if self.parallel { "Par" } else { "Seq" }.to_owned());
        match self.repeat {
            Repeat::Exhaust => s.push_str("_Exhaust"),
            Repeat::Count(n) if n > 1 => s.push_str(&format!("_{n}")),
            _ => {}
        }
        if let Some(r) = self.rate {
            s.push_str(&format!(
                "_{}/{}",
                r.count,
                if r.per_minute { "min" } else { "sec" }
            ));
        }
        if self.parallel && !s.to_lowercase().contains("par") {
            s.push_str("_Par");
        }
        s
    }

    /// Sets `>` on this sequence and every sequence below it
    /// (`TaskSequence.setNoChildReport`).
    fn set_no_child_stats(&mut self) {
        self.no_child_stats = true;
        for c in &mut self.children {
            if let Node::Seq(s) = c {
                s.set_no_child_stats();
            }
        }
    }
}

/// A node of the tree.
#[derive(Debug, Clone, PartialEq)]
pub enum Node {
    /// A leaf task.
    Task(TaskNode),
    /// A sequence.
    Seq(SeqNode),
}

impl From<TaskNode> for Node {
    fn from(t: TaskNode) -> Node {
        Node::Task(t)
    }
}

impl From<SeqNode> for Node {
    fn from(s: SeqNode) -> Node {
        Node::Seq(s)
    }
}

impl Node {
    /// The name in reports.
    #[must_use]
    pub fn display_name(&self) -> String {
        match self {
            Node::Task(t) => t.display_name(),
            Node::Seq(s) => s.display_name(),
        }
    }

    fn background_mut(&mut self) -> &mut Option<i64> {
        match self {
            Node::Task(t) => &mut t.background,
            Node::Seq(s) => &mut s.background,
        }
    }
}

/// The report tasks that take a prefix word (Lucene: `instanceof
/// RepSumByPrefTask`, which `RepSelectByPrefTask` and
/// `RepSumByPrefRoundTask` extend).
pub const PREFIX_TASKS: [&str; 3] = ["RepSumByPref", "RepSelectByPref", "RepSumByPrefRound"];

#[derive(Debug, Clone, PartialEq)]
enum Tok {
    Word(String),
    Num(f64),
    Quoted(String),
    Char(char),
    /// The raw text of a parenthesised parameter list, without its outer
    /// parentheses.
    Params(String),
}

struct Lexer<'a> {
    chars: Vec<char>,
    pos: usize,
    line: usize,
    _text: &'a str,
}

fn is_word_start(c: char) -> bool {
    c.is_alphabetic() || c == '_'
}

fn is_word_part(c: char) -> bool {
    c.is_alphanumeric() || matches!(c, '_' | '.' | '-')
}

impl<'a> Lexer<'a> {
    fn new(text: &'a str, first_line: usize) -> Lexer<'a> {
        Lexer {
            chars: text.chars().collect(),
            pos: 0,
            line: first_line,
            _text: text,
        }
    }

    fn peek(&self) -> Option<char> {
        self.chars.get(self.pos).copied()
    }

    fn peek_at(&self, k: usize) -> Option<char> {
        self.chars.get(self.pos + k).copied()
    }

    fn bump(&mut self) -> Option<char> {
        let c = self.peek()?;
        self.pos += 1;
        if c == '\n' {
            self.line += 1;
        }
        Some(c)
    }

    fn skip_blank(&mut self) {
        while let Some(c) = self.peek() {
            if c.is_whitespace() {
                self.bump();
            } else if c == '#' {
                while let Some(c) = self.peek() {
                    if c == '\n' {
                        break;
                    }
                    self.bump();
                }
            } else {
                break;
            }
        }
    }

    /// The next token and its line, or `None` at the end.
    fn next(&mut self) -> Result<Option<(Tok, usize)>, AlgError> {
        self.skip_blank();
        let line = self.line;
        let Some(c) = self.peek() else {
            return Ok(None);
        };
        let starts_number = c.is_ascii_digit()
            || (c == '.' && self.peek_at(1).is_some_and(|d| d.is_ascii_digit()))
            || (c == '-'
                && self
                    .peek_at(1)
                    .is_some_and(|d| d.is_ascii_digit() || d == '.'));
        if starts_number {
            let mut s = String::new();
            s.push(self.bump().expect("peeked"));
            while let Some(d) = self.peek() {
                if d.is_ascii_digit() || d == '.' {
                    s.push(d);
                    self.bump();
                } else {
                    break;
                }
            }
            let n: f64 = s.parse().map_err(|_| AlgError {
                line,
                message: format!("not a number: {s:?}"),
            })?;
            return Ok(Some((Tok::Num(n), line)));
        }
        if is_word_start(c) {
            let mut s = String::new();
            while let Some(d) = self.peek() {
                if is_word_part(d) {
                    s.push(d);
                    self.bump();
                } else {
                    break;
                }
            }
            return Ok(Some((Tok::Word(s), line)));
        }
        if c == '"' || c == '\'' {
            self.bump();
            let mut s = String::new();
            loop {
                match self.bump() {
                    None | Some('\n') => {
                        return Err(AlgError {
                            line,
                            message: format!("unterminated quoted name: {c}{s}"),
                        });
                    }
                    Some('\\') => {
                        if let Some(e) = self.bump() {
                            s.push(e);
                        }
                    }
                    Some(q) if q == c => break,
                    Some(o) => s.push(o),
                }
            }
            return Ok(Some((Tok::Quoted(s), line)));
        }
        self.bump();
        Ok(Some((Tok::Char(c), line)))
    }

    /// After a `(`: the raw text up to the balancing `)`, over several
    /// lines if needed (Lucene `BALANCED_PARENS`).
    fn params(&mut self, open_line: usize) -> Result<String, AlgError> {
        let mut depth = 1usize;
        let mut s = String::new();
        let mut quote: Option<char> = None;
        loop {
            let Some(c) = self.bump() else {
                return Err(AlgError {
                    line: open_line,
                    message: "unexpected end of file in task parameters: no `)`".to_owned(),
                });
            };
            match (quote, c) {
                (Some(q), c) if c == q => quote = None,
                (Some(_), _) => {}
                (None, '"' | '\'') => quote = Some(c),
                (None, '(') => depth += 1,
                (None, ')') => {
                    depth -= 1;
                    if depth == 0 {
                        return Ok(s.trim().to_owned());
                    }
                }
                _ => {}
            }
            s.push(c);
        }
    }
}

/// A token stream with one token of push-back (`StreamTokenizer.pushBack`).
struct Tokens<'a> {
    lex: Lexer<'a>,
    back: Option<(Tok, usize)>,
    last_line: usize,
}

impl Tokens<'_> {
    fn next(&mut self) -> Result<Option<(Tok, usize)>, AlgError> {
        if let Some(t) = self.back.take() {
            self.last_line = t.1;
            return Ok(Some(t));
        }
        let t = self.lex.next()?;
        if let Some((Tok::Char('('), line)) = &t {
            let line = *line;
            let p = self.lex.params(line)?;
            self.last_line = line;
            return Ok(Some((Tok::Params(p), line)));
        }
        if let Some((_, l)) = &t {
            self.last_line = *l;
        }
        Ok(t)
    }

    fn push_back(&mut self, t: (Tok, usize)) {
        self.back = Some(t);
    }

    fn error(&self, message: impl Into<String>) -> AlgError {
        AlgError {
            line: self.last_line,
            message: message.into(),
        }
    }
}

/// One level of the sequence stack while parsing.
struct Open {
    seq: SeqNode,
    /// Whether the sequence came from the file (`{`/`[`), else the
    /// implicit root.
    collapsible: bool,
}

/// Parses an algorithm text whose first line is file line `first_line`.
///
/// # Errors
///
/// A malformed text, naming the line of the offending token.
pub fn parse(text: &str, first_line: usize) -> Result<Node, AlgError> {
    let mut t = Tokens {
        lex: Lexer::new(text, first_line),
        back: None,
        last_line: first_line,
    };
    // The root: an unnamed serial sequence (Lucene: `new TaskSequence(runData,
    // null, null, false)`), collapsible since it has no name.
    let mut stack: Vec<Open> = vec![Open {
        seq: SeqNode::new(false, None, first_line),
        collapsible: true,
    }];
    // Collapsibility of each finished sequence, by path, is only needed for
    // the root chain; a named sequence is never collapsed.
    let mut colon_ok = false;
    let mut disable_next = false;
    // Whether the last added node exists (`prevTask != null`).
    let mut have_prev = false;
    while let Some((tok, line)) = t.next()? {
        match tok {
            Tok::Word(name) => {
                let mut task = TaskNode::new(&name);
                task.line = line;
                task.disable_count = disable_next;
                disable_next = false;
                if PREFIX_TASKS.contains(&name.as_str()) {
                    match t.next()? {
                        Some((Tok::Word(p), _)) if !p.is_empty() => task.prefix = Some(p),
                        _ => return Err(t.error(format!("{name} needs a prefix word"))),
                    }
                }
                match t.next()? {
                    Some((Tok::Params(p), _)) => {
                        if !p.is_empty() {
                            task.params = Some(p);
                        }
                    }
                    Some(other) => t.push_back(other),
                    None => {}
                }
                stack
                    .last_mut()
                    .expect("the root is never popped")
                    .seq
                    .children
                    .push(Node::Task(task));
                colon_ok = false;
                have_prev = true;
            }
            Tok::Char(':') => {
                if !colon_ok {
                    return Err(t.error("`:` is allowed only after a closing `}`, `]` or `>`"));
                }
                colon_ok = false;
                let seq = last_seq(&mut stack);
                match t.next()? {
                    Some((Tok::Char('*'), _)) => {
                        if seq.parallel {
                            return Err(
                                t.error("`: *` (exhaust) is not allowed for a parallel sequence")
                            );
                        }
                        seq.repeat = Repeat::Exhaust;
                    }
                    Some((Tok::Num(n), _)) => match t.next()? {
                        Some((Tok::Word(w), _)) if w == "s" => {
                            if !n.is_finite() || n < 0.0 {
                                return Err(t.error(format!("not a run time in seconds: {n}")));
                            }
                            seq.repeat = Repeat::Seconds(n);
                        }
                        other => {
                            if let Some(o) = other {
                                t.push_back(o);
                            }
                            if n < 0.0 || n.fract() != 0.0 {
                                return Err(t.error(format!("not a repetition count: {n}")));
                            }
                            // Lucene casts to int; counts are whole numbers.
                            #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
                            {
                                seq.repeat = Repeat::Count(n as u64);
                            }
                        }
                    },
                    _ => return Err(t.error("expected a repetition count, `*` or `Ns` after `:`")),
                }
                match t.next()? {
                    Some((Tok::Char(':'), _)) => {
                        let n = match t.next()? {
                            Some((Tok::Num(n), _)) if n >= 1.0 && n.fract() == 0.0 => n,
                            _ => {
                                return Err(t.error(
                                    "expected a rate (a whole number ≥ 1) after the second `:`",
                                ));
                            }
                        };
                        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
                        let count = n as u64;
                        let per_minute = match t.next()? {
                            Some((Tok::Char('/'), _)) => match t.next()? {
                                Some((Tok::Word(u), _)) if u.eq_ignore_ascii_case("min") => true,
                                Some((Tok::Word(u), _)) if u.eq_ignore_ascii_case("sec") => false,
                                _ => return Err(t.error("expected the rate unit `min` or `sec`")),
                            },
                            other => {
                                if let Some(o) = other {
                                    t.push_back(o);
                                }
                                false
                            }
                        };
                        last_seq(&mut stack).rate = Some(Rate { count, per_minute });
                    }
                    Some(other) => t.push_back(other),
                    None => {}
                }
            }
            Tok::Char(c @ ('{' | '[')) => {
                let name = match t.next()? {
                    Some((Tok::Quoted(n), _)) => {
                        if n.is_empty() {
                            return Err(t.error("an empty sequence name"));
                        }
                        Some(n)
                    }
                    Some(other) => {
                        t.push_back(other);
                        None
                    }
                    None => None,
                };
                stack.push(Open {
                    seq: SeqNode::new(c == '[', name, line),
                    collapsible: false,
                });
                colon_ok = false;
            }
            Tok::Char('&') => {
                // Errors name the line of the `&` itself, not of the token
                // read ahead for its priority.
                let at = |message: &str| AlgError {
                    line,
                    message: message.to_owned(),
                };
                if stack.last().expect("root").seq.parallel {
                    return Err(at(
                        "background tasks (`&`) are allowed only within a serial sequence",
                    ));
                }
                let pri = match t.next()? {
                    Some((Tok::Num(n), _)) => {
                        if n.fract() != 0.0 {
                            return Err(t.error(format!("not a priority: {n}")));
                        }
                        #[allow(clippy::cast_possible_truncation)]
                        let p = n as i64;
                        p
                    }
                    Some(other) => {
                        t.push_back(other);
                        0
                    }
                    None => 0,
                };
                if !have_prev {
                    return Err(at("`&` was unexpected: no task before it"));
                }
                let prev = stack
                    .last_mut()
                    .expect("root")
                    .seq
                    .children
                    .last_mut()
                    .ok_or_else(|| at("`&` was unexpected: no task before it"))?;
                let bg = prev.background_mut();
                if bg.is_some() {
                    return Err(at("double `&` was unexpected"));
                }
                *bg = Some(pri);
            }
            Tok::Char(c @ ('>' | '}' | ']')) => {
                if stack.len() == 1 {
                    return Err(t.error(format!("`{c}` closes no sequence")));
                }
                let mut open = stack.pop().expect("checked");
                if c == '>' {
                    open.seq.set_no_child_stats();
                } else if (c == ']') != open.seq.parallel {
                    return Err(t.error(format!(
                        "`{c}` closes the {} sequence opened on line {}",
                        if open.seq.parallel {
                            "parallel"
                        } else {
                            "serial"
                        },
                        open.seq.line
                    )));
                }
                stack
                    .last_mut()
                    .expect("root")
                    .seq
                    .children
                    .push(Node::Seq(open.seq));
                colon_ok = true;
                have_prev = true;
            }
            Tok::Char('-') => disable_next = true,
            Tok::Char(c) => return Err(t.error(format!("unexpected character `{c}`"))),
            Tok::Num(n) => return Err(t.error(format!("unexpected number {n}"))),
            Tok::Quoted(q) => return Err(t.error(format!("unexpected quoted text {q:?}"))),
            Tok::Params(p) => return Err(t.error(format!("unexpected parameters ({p})"))),
        }
    }
    if stack.len() != 1 {
        let open = stack.last().expect("non-empty");
        return Err(AlgError {
            line: open.seq.line,
            message: "unmatched sequence: no closing bracket".to_owned(),
        });
    }
    let root = stack.pop().expect("root");
    Ok(collapse(root.seq, root.collapsible))
}

/// The sequence the last `}`/`]`/`>` closed: the last child of the open
/// sequence (`prevTask` after a close).
fn last_seq(stack: &mut [Open]) -> &mut SeqNode {
    match stack.last_mut().expect("root").seq.children.last_mut() {
        Some(Node::Seq(s)) => s,
        _ => unreachable!("colon_ok is set only after a sequence closes"),
    }
}

/// Removes redundant top-level sequences (`Algorithm.java:293-306`): while
/// the root is unnamed, runs once, has no rate and holds exactly one
/// sequence, that sequence becomes the root.
fn collapse(root: SeqNode, mut collapsible: bool) -> Node {
    let mut root = root;
    while collapsible
        && root.repeat == Repeat::Count(1)
        && root.rate.is_none()
        && root.children.len() == 1
        && matches!(root.children[0], Node::Seq(_))
    {
        let Some(Node::Seq(child)) = root.children.pop() else {
            unreachable!("checked")
        };
        // Lucene continues the loop on the child; a named child is not
        // collapsible (`collapsible = (name == null)`).
        collapsible = child.name.is_none();
        root = child;
    }
    Node::Seq(root)
}

/// Writes the tree as Lucene's `TaskSequence.toString` does, one node per
/// line, indented by four spaces per depth.
#[must_use]
pub fn render(node: &Node) -> String {
    fn go(node: &Node, depth: usize, out: &mut String) {
        let pad = " ".repeat(4 * depth);
        match node {
            Node::Task(t) => {
                out.push_str(&pad);
                if t.disable_count {
                    out.push('-');
                }
                out.push_str(&t.display_name());
                if let Some(p) = &t.prefix {
                    out.push(' ');
                    out.push_str(p);
                }
                if let Some(b) = t.background {
                    out.push_str(" &");
                    if b != 0 {
                        out.push_str(&b.to_string());
                    }
                }
                out.push('\n');
            }
            Node::Seq(s) => {
                out.push_str(&pad);
                out.push_str(&s.display_name());
                out.push_str(if s.parallel { " [\n" } else { " {\n" });
                for c in &s.children {
                    go(c, depth + 1, out);
                }
                out.push_str(&pad);
                out.push_str(if s.no_child_stats {
                    ">"
                } else if s.parallel {
                    "]"
                } else {
                    "}"
                });
                match s.repeat {
                    Repeat::Seconds(x) => out.push_str(&format!(" {x}s")),
                    Repeat::Count(n) if n > 1 => out.push_str(&format!(" * {n}")),
                    Repeat::Exhaust => out.push_str(" * EXHAUST"),
                    Repeat::Count(_) => {}
                }
                if let Some(r) = s.rate {
                    out.push_str(&format!(
                        ",  rate: {}/{}",
                        r.count,
                        if r.per_minute { "min" } else { "sec" }
                    ));
                }
                if let Some(b) = s.background {
                    out.push_str(" &");
                    if b != 0 {
                        out.push_str(&b.to_string());
                    }
                }
                out.push('\n');
            }
        }
    }
    let mut out = String::new();
    go(node, 0, &mut out);
    out
}
