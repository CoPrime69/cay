//! A small recognizer for the GBNF subset the grammar builder writes (one rule per line; string
//! literals, character classes, rule names, groups, `|` and the `?`, `*`, `+` suffixes), so the tests
//! can ask whether the generated grammar itself accepts a line. Test code only: it finds every end
//! position of every rule, which is fine for one route line.

use std::cell::RefCell;
use std::collections::{BTreeSet, HashMap};

#[derive(Debug)]
enum Expr {
    Lit(Vec<char>),
    /// Inclusive ranges; a single character is a range of one.
    Class(Vec<(char, char)>),
    Rule(String),
    Seq(Vec<Expr>),
    Alt(Vec<Expr>),
    Opt(Box<Expr>),
    Star(Box<Expr>),
    Plus(Box<Expr>),
}

pub struct Grammar {
    rules: HashMap<String, Expr>,
    memo: RefCell<HashMap<(String, usize), BTreeSet<usize>>>,
}

impl Grammar {
    /// Parses the text, and refuses a grammar with no `root`, a rule defined twice or a reference
    /// to a rule it does not define, as llama.cpp does.
    pub fn parse(text: &str) -> Result<Grammar, String> {
        let mut rules = HashMap::new();
        for line in text.lines().filter(|l| !l.trim().is_empty()) {
            let (name, body) = line
                .split_once(" ::= ")
                .ok_or_else(|| format!("no ::= in {line:?}"))?;
            let mut p = P {
                c: body.chars().collect(),
                i: 0,
            };
            let expr = p.alt()?;
            p.ws();
            if p.i != p.c.len() {
                return Err(format!("trailing text in rule {name}"));
            }
            if rules.insert(name.to_string(), expr).is_some() {
                return Err(format!("rule {name} defined twice"));
            }
        }
        if !rules.contains_key("root") {
            return Err("no root rule".into());
        }
        let mut refs = Vec::new();
        for e in rules.values() {
            collect_refs(e, &mut refs);
        }
        if let Some(missing) = refs.iter().find(|r| !rules.contains_key(*r)) {
            return Err(format!("undefined rule {missing}"));
        }
        Ok(Grammar {
            rules,
            memo: RefCell::default(),
        })
    }

    pub fn accepts(&self, s: &str) -> bool {
        self.memo.borrow_mut().clear();
        let input: Vec<char> = s.chars().collect();
        self.rule("root", &input, 0).contains(&input.len())
    }

    fn rule(&self, name: &str, s: &[char], at: usize) -> BTreeSet<usize> {
        let key = (name.to_string(), at);
        if let Some(hit) = self.memo.borrow().get(&key) {
            return hit.clone();
        }
        let ends = self.ends(&self.rules[name], s, at);
        self.memo.borrow_mut().insert(key, ends.clone());
        ends
    }

    fn ends(&self, e: &Expr, s: &[char], at: usize) -> BTreeSet<usize> {
        match e {
            Expr::Lit(l) => {
                let end = at + l.len();
                (s.get(at..end) == Some(&l[..]))
                    .then_some(end)
                    .into_iter()
                    .collect()
            }
            Expr::Class(ranges) => s
                .get(at)
                .filter(|c| ranges.iter().any(|(a, b)| (a..=b).contains(c)))
                .map(|_| at + 1)
                .into_iter()
                .collect(),
            Expr::Rule(name) => self.rule(name, s, at),
            Expr::Seq(items) => items.iter().fold(BTreeSet::from([at]), |from, item| {
                from.iter().flat_map(|&p| self.ends(item, s, p)).collect()
            }),
            Expr::Alt(alts) => alts.iter().flat_map(|a| self.ends(a, s, at)).collect(),
            Expr::Opt(inner) => {
                let mut out = self.ends(inner, s, at);
                out.insert(at);
                out
            }
            Expr::Star(inner) | Expr::Plus(inner) => {
                let mut out = BTreeSet::new();
                let mut frontier = self.ends(inner, s, at);
                while !frontier.is_empty() {
                    let new: BTreeSet<usize> = frontier.difference(&out).copied().collect();
                    out.extend(new.iter().copied());
                    frontier = new.iter().flat_map(|&p| self.ends(inner, s, p)).collect();
                }
                if matches!(e, Expr::Star(_)) {
                    out.insert(at);
                }
                out
            }
        }
    }
}

fn collect_refs(e: &Expr, out: &mut Vec<String>) {
    match e {
        Expr::Rule(n) => out.push(n.clone()),
        Expr::Seq(v) | Expr::Alt(v) => v.iter().for_each(|x| collect_refs(x, out)),
        Expr::Opt(x) | Expr::Star(x) | Expr::Plus(x) => collect_refs(x, out),
        Expr::Lit(_) | Expr::Class(_) => {}
    }
}

struct P {
    c: Vec<char>,
    i: usize,
}

impl P {
    fn ws(&mut self) {
        while self.c.get(self.i).is_some_and(|c| c.is_whitespace()) {
            self.i += 1;
        }
    }

    fn peek(&mut self) -> Option<char> {
        self.ws();
        self.c.get(self.i).copied()
    }

    fn alt(&mut self) -> Result<Expr, String> {
        let mut alts = vec![self.seq()?];
        while self.peek() == Some('|') {
            self.i += 1;
            alts.push(self.seq()?);
        }
        Ok(if alts.len() == 1 {
            alts.pop().unwrap()
        } else {
            Expr::Alt(alts)
        })
    }

    fn seq(&mut self) -> Result<Expr, String> {
        let mut items = Vec::new();
        while let Some(c) = self.peek() {
            if c == '|' || c == ')' {
                break;
            }
            let mut item = self.atom()?;
            while let Some(op) = self.c.get(self.i).copied().filter(|c| "?*+".contains(*c)) {
                self.i += 1;
                item = match op {
                    '?' => Expr::Opt(Box::new(item)),
                    '*' => Expr::Star(Box::new(item)),
                    _ => Expr::Plus(Box::new(item)),
                };
            }
            items.push(item);
        }
        if items.is_empty() {
            return Err("empty sequence".into());
        }
        Ok(Expr::Seq(items))
    }

    fn atom(&mut self) -> Result<Expr, String> {
        let c = self.peek().ok_or("unexpected end")?;
        self.i += 1;
        match c {
            '"' => {
                let mut lit = Vec::new();
                loop {
                    match self.c.get(self.i).copied().ok_or("open literal")? {
                        '"' => break,
                        '\\' => {
                            self.i += 1;
                            lit.push(self.escape()?);
                        }
                        other => lit.push(other),
                    }
                    self.i += 1;
                }
                self.i += 1;
                Ok(Expr::Lit(lit))
            }
            '[' => {
                let mut ranges = Vec::new();
                while self.c.get(self.i) != Some(&']') {
                    let a = self.class_char()?;
                    if self.c.get(self.i) == Some(&'-') && self.c.get(self.i + 1) != Some(&']') {
                        self.i += 1;
                        let b = self.class_char()?;
                        if b < a {
                            return Err(format!("range {a}-{b} runs backwards"));
                        }
                        ranges.push((a, b));
                    } else {
                        ranges.push((a, a));
                    }
                }
                self.i += 1;
                if ranges.is_empty() {
                    return Err("empty class".into());
                }
                Ok(Expr::Class(ranges))
            }
            '(' => {
                let inner = self.alt()?;
                if self.peek() != Some(')') {
                    return Err("unclosed group".into());
                }
                self.i += 1;
                Ok(inner)
            }
            c if c.is_ascii_alphanumeric() || c == '-' => {
                let start = self.i - 1;
                while self
                    .c
                    .get(self.i)
                    .is_some_and(|c| c.is_ascii_alphanumeric() || *c == '-')
                {
                    self.i += 1;
                }
                Ok(Expr::Rule(self.c[start..self.i].iter().collect()))
            }
            other => Err(format!("unexpected {other:?}")),
        }
    }

    fn class_char(&mut self) -> Result<char, String> {
        let c = self.c.get(self.i).copied().ok_or("open class")?;
        self.i += 1;
        if c == '\\' {
            let e = self.escape()?;
            self.i += 1;
            return Ok(e);
        }
        Ok(c)
    }

    /// The character after a backslash (at `self.i`); leaves `self.i` on it.
    fn escape(&mut self) -> Result<char, String> {
        Ok(match self.c.get(self.i).copied().ok_or("open escape")? {
            'n' => '\n',
            'r' => '\r',
            't' => '\t',
            other => other,
        })
    }
}
