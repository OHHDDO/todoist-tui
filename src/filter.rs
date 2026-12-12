use crate::model::{Project, Task};
use chrono::{Datelike, Local, NaiveDate};

#[derive(Clone, Debug)]
enum Expr {
    Term(String),
    Not(Box<Expr>),
    And(Box<Expr>, Box<Expr>),
    Or(Box<Expr>, Box<Expr>),
}

pub struct Filter {
    expr: Option<Expr>,
}

impl Filter {
    pub fn parse(input: &str) -> Result<Self, String> {
        let tokens = tokenize(input)?;
        if tokens.is_empty() {
            return Ok(Self { expr: None });
        }
        let mut p = Parser { tokens, pos: 0 };
        let expr = p.or()?;
        if p.pos != p.tokens.len() {
            return Err(format!("unexpected token: {}", p.tokens[p.pos]));
        }
        Ok(Self { expr: Some(expr) })
    }

    pub fn matches(&self, t: &Task, projects: &[Project]) -> bool {
        self.expr.as_ref().is_none_or(|e| evaluate(e, t, projects))
    }
}

fn tokenize(s: &str) -> Result<Vec<String>, String> {
    let mut out = Vec::new();
    let mut word = String::new();
    for c in s.chars() {
        match c {
            '(' | ')' => {
                if !word.is_empty() {
                    out.push(std::mem::take(&mut word));
                }
                out.push(c.to_string());
            }
            c if c.is_whitespace() => {
                if !word.is_empty() {
                    out.push(std::mem::take(&mut word));
                }
            }
            _ => word.push(c),
        }
    }
    if !word.is_empty() {
        out.push(word);
    }
    Ok(out)
}

struct Parser {
    tokens: Vec<String>,
    pos: usize,
}
impl Parser {
    fn or(&mut self) -> Result<Expr, String> {
        let mut left = self.and()?;
        while self
            .peek()
            .is_some_and(|s| s.eq_ignore_ascii_case("or") || s == "|")
        {
            self.pos += 1;
            left = Expr::Or(Box::new(left), Box::new(self.and()?));
        }
        Ok(left)
    }
    fn and(&mut self) -> Result<Expr, String> {
        let mut left = self.unary()?;
        loop {
            if self
                .peek()
                .is_some_and(|s| s.eq_ignore_ascii_case("and") || s == "&")
            {
                self.pos += 1;
                left = Expr::And(Box::new(left), Box::new(self.unary()?));
            } else if self
                .peek()
                .is_some_and(|s| s != ")" && !s.eq_ignore_ascii_case("or") && s != "|")
            {
                left = Expr::And(Box::new(left), Box::new(self.unary()?));
            } else {
                break;
            }
        }
        Ok(left)
    }
    fn unary(&mut self) -> Result<Expr, String> {
        if self
            .peek()
            .is_some_and(|s| s.eq_ignore_ascii_case("not") || s == "!")
        {
            self.pos += 1;
            return Ok(Expr::Not(Box::new(self.unary()?)));
        }
        if self.peek().is_some_and(|s| s == "(") {
            self.pos += 1;
            let e = self.or()?;
            if self.peek().is_none_or(|s| s != ")") {
                return Err("missing closing parenthesis".into());
            }
            self.pos += 1;
            return Ok(e);
        }
        let term = self.peek().ok_or("expected a filter term")?.to_string();
        if term == ")" || term.eq_ignore_ascii_case("and") || term.eq_ignore_ascii_case("or") {
            return Err(format!("unexpected token: {term}"));
        }
        self.pos += 1;
        Ok(Expr::Term(term))
    }
    fn peek(&self) -> Option<&str> {
        self.tokens.get(self.pos).map(String::as_str)
    }
}

fn evaluate(e: &Expr, t: &Task, projects: &[Project]) -> bool {
    match e {
        Expr::Not(x) => !evaluate(x, t, projects),
        Expr::And(a, b) => evaluate(a, t, projects) && evaluate(b, t, projects),
        Expr::Or(a, b) => evaluate(a, t, projects) || evaluate(b, t, projects),
        Expr::Term(s) => term(s, t, projects),
    }
}
fn term(s: &str, t: &Task, projects: &[Project]) -> bool {
    if let Some(v) = s.strip_prefix("due:") {
        let today = Local::now().date_naive();
        if let Some((mode, amount)) = v
            .strip_prefix("within:")
            .map(|amount| ("within", amount))
            .or_else(|| v.strip_prefix("in:").map(|amount| ("in", amount)))
        {
            let days = amount
                .strip_suffix('d')
                .unwrap_or(amount)
                .parse::<i64>()
                .ok()
                .filter(|days| (0..=36_500).contains(days));
            return days.is_some_and(|days| {
                due_date(t).is_some_and(|date| {
                    let target = today + chrono::Duration::days(days);
                    if mode == "in" {
                        date == target
                    } else {
                        date >= today && date <= target
                    }
                })
            });
        }
        return match v.to_lowercase().as_str() {
            "none" | "undated" => t.due.is_none(),
            "any" => t.due.is_some(),
            "overdue" => t
                .due
                .as_ref()
                .and_then(|d| {
                    NaiveDate::parse_from_str(&d.date[..10.min(d.date.len())], "%Y-%m-%d").ok()
                })
                .is_some_and(|d| d < today),
            "today" => due_date(t).is_some_and(|d| d == today),
            "tomorrow" => due_date(t).is_some_and(|d| d == today.succ_opt().unwrap_or(today)),
            "week" | "this-week" => {
                let start =
                    today - chrono::Duration::days(today.weekday().num_days_from_monday() as i64);
                let end = start + chrono::Duration::days(7);
                due_date(t).is_some_and(|d| d >= start && d < end)
            }
            _ => due_date(t).is_some_and(|d| {
                d == NaiveDate::parse_from_str(v, "%Y-%m-%d")
                    .ok()
                    .unwrap_or(NaiveDate::MIN)
            }),
        };
    }
    if let Some(v) = s.strip_prefix("project:") {
        return projects
            .iter()
            .find(|p| p.id == t.project_id)
            .is_some_and(|p| p.name.to_lowercase().contains(&v.to_lowercase()));
    }
    if let Some(v) = s.strip_prefix("label:") {
        return t.labels.iter().any(|l| l.eq_ignore_ascii_case(v));
    }
    if let Some(v) = s.strip_prefix("priority:") {
        return v.parse::<u8>().ok() == Some(t.priority);
    }
    if let Some(v) = s.strip_prefix("text:") {
        return t.content.to_lowercase().contains(&v.to_lowercase())
            || t.description.to_lowercase().contains(&v.to_lowercase());
    }
    t.content.to_lowercase().contains(&s.to_lowercase())
}
fn due_date(t: &Task) -> Option<NaiveDate> {
    t.due
        .as_ref()
        .and_then(|d| NaiveDate::parse_from_str(&d.date[..10.min(d.date.len())], "%Y-%m-%d").ok())
}
