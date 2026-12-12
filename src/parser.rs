use crate::ast::*;

#[derive(Debug, Clone, PartialEq)]
enum Token {
    Word(String),
    Str(String), // things in quotes like where name = 'curl'
    Num(u64),
    Equals,
    Op(Op), // != < > <= >=
    Comma,
    Star,
    Open,
    Close,
}

struct Parser {
    tokens: Vec<Token>,
    pos: usize,
}

impl Parser {
    fn next(&mut self) -> Option<Token> {
        let token = self.tokens.get(self.pos)?.clone();
        self.pos += 1;
        Some(token)
    }

    fn peek(&self) -> Option<Token> {
        let token = self.tokens.get(self.pos)?.clone();
        Some(token)
    }

    fn expect(&mut self, want: Token) -> Option<()> {
        if self.next()? == want { Some(()) } else { None }
    }

    // moves past the keyword if it is next
    fn eat(&mut self, keyword: &str) -> bool {
        if self.peek() == Some(Token::Word(keyword.to_string())) {
            self.pos += 1;
            true
        } else {
            false
        }
    }

    fn word(&mut self) -> Option<String> {
        match self.next()? {
            Token::Word(w) => Some(w),
            _ => None,
        }
    }

    fn num(&mut self) -> Option<u64> {
        match self.next()? {
            Token::Num(n) => Some(n),
            _ => None,
        }
    }

    fn value(&mut self) -> Option<String> {
        match self.next()? {
            Token::Str(w) => Some(w),
            Token::Num(n) => Some(n.to_string()),
            _ => None,
        }
    }

    fn op(&mut self) -> Option<Op> {
        match self.next()? {
            Token::Equals => Some(Op::Eq),
            Token::Op(op) => Some(op),
            _ => None,
        }
    }

    fn parse_cond(&mut self) -> Option<Cond> {
        let column = self.word()?;
        let op = self.op()?;
        let value = self.value()?;
        let condition = Cond { column, op, value };
        Some(condition)
    }

    fn parse_conds(&mut self) -> Option<Vec<Cond>> {
        let mut conds = Vec::new();
        conds.push(self.parse_cond()?);
        while self.eat("AND") {
            conds.push(self.parse_cond()?);
        }
        Some(conds)
    }

    // a column name, or COUNT(*) which is called "count"
    fn parse_item(&mut self) -> Option<String> {
        if self.eat("COUNT") {
            self.expect(Token::Open)?;
            self.expect(Token::Star)?;
            self.expect(Token::Close)?;
            Some("count".to_string())
        } else {
            self.word()
        }
    }

    fn parse_list(&mut self) -> Option<Vec<String>> {
        let mut items = vec![self.parse_item()?];
        while self.peek() == Some(Token::Comma) {
            self.next();
            items.push(self.parse_item()?);
        }
        Some(items)
    }

    fn parse_columns(&mut self) -> Option<Vec<String>> {
        if self.peek() == Some(Token::Star) {
            self.next();
            // filled in once the table is known
            Some(vec!["*".to_string()])
        } else {
            self.parse_list()
        }
    }

    fn parse_record(&mut self) -> Option<Record> {
        self.expect(Token::Word("RECORD".to_string()))?;
        let count = self.peek() == Some(Token::Word("COUNT".to_string()));
        if count {
            self.parse_item()?;
            self.expect(Token::Word("FROM".to_string()))?;
        }
        let table = self.word()?;
        let mut conds = Vec::new();
        if self.eat("WHERE") {
            conds = self.parse_conds()?;
        }
        let mut group_by = Vec::new();
        if count && self.eat("GROUP") {
            self.expect(Token::Word("BY".to_string()))?;
            group_by = self.parse_list()?;
        }
        self.expect(Token::Word("FOR".to_string()))?;
        let seconds = self.num()?;
        Some(Record {
            table,
            conds,
            seconds,
            count,
            group_by,
        })
    }

    fn parse_select(&mut self) -> Option<Select> {
        self.expect(Token::Word("SELECT".to_string()))?;
        let mut columns = self.parse_columns()?;
        self.expect(Token::Word("FROM".to_string()))?;
        let table = self.word()?;
        if columns == ["*"] {
            columns = columns_of(&table).iter().map(|c| c.to_string()).collect();
        }
        let mut during = None;
        if self.eat("DURING") {
            self.expect(Token::Word("LAST".to_string()))?;
            let n = self.num()?;
            let unit = unit_seconds(&self.word()?)?;
            during = Some(n.checked_mul(unit)?);
        }
        let mut conds = Vec::new();
        if self.eat("WHERE") {
            conds = self.parse_conds()?;
        }
        let mut group_by = Vec::new();
        if self.eat("GROUP") {
            self.expect(Token::Word("BY".to_string()))?;
            group_by = self.parse_list()?;
        }
        let mut order_by = None;
        if self.eat("ORDER") {
            self.expect(Token::Word("BY".to_string()))?;
            // ORDER BY count works as well as ORDER BY COUNT(*)
            let column = if self.peek() == Some(Token::Word("COUNT".to_string()))
                && self.tokens.get(self.pos + 1) != Some(&Token::Open)
            {
                self.next();
                "count".to_string()
            } else {
                self.parse_item()?
            };
            let desc = self.eat("DESC");
            if !desc {
                self.eat("ASC");
            }
            order_by = Some(Order { column, desc });
        }
        let mut limit = None;
        if self.eat("LIMIT") {
            limit = Some(self.num()? as usize);
        }
        Some(Select {
            columns,
            table,
            during,
            conds,
            group_by,
            order_by,
            limit,
        })
    }
}

fn unit_seconds(unit: &str) -> Option<u64> {
    match unit {
        "SECOND" | "SECONDS" => Some(1),
        "MINUTE" | "MINUTES" => Some(60),
        "HOUR" | "HOURS" => Some(3600),
        "DAY" | "DAYS" => Some(86400),
        _ => None,
    }
}

fn tokenize(text: &str) -> Option<Vec<Token>> {
    let chars: Vec<char> = text.chars().collect();
    let mut tokens = Vec::new();
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        if c.is_whitespace() {
            i += 1;
        } else if c == ',' {
            tokens.push(Token::Comma);
            i += 1;
        } else if c == '=' {
            tokens.push(Token::Equals);
            i += 1;
        } else if c == '*' {
            tokens.push(Token::Star);
            i += 1;
        } else if c == '(' {
            tokens.push(Token::Open);
            i += 1;
        } else if c == ')' {
            tokens.push(Token::Close);
            i += 1;
        } else if c == '<' || c == '>' || c == '!' {
            let with_eq = chars.get(i + 1) == Some(&'=');
            let op = match (c, with_eq) {
                ('<', false) => Op::Lt,
                ('<', true) => Op::Le,
                ('>', false) => Op::Gt,
                ('>', true) => Op::Ge,
                ('!', true) => Op::Ne,
                _ => return None, // a ! on its own
            };
            tokens.push(Token::Op(op));
            i += if with_eq { 2 } else { 1 };
        } else if c.is_alphabetic() {
            let mut word = String::new();
            while i < chars.len() && (chars[i].is_alphanumeric() || chars[i] == '_') {
                word.push(chars[i]);
                i += 1;
            }
            let upper = word.to_uppercase();
            if KEYWORDS.contains(&upper.as_str()) {
                word = upper;
            }
            tokens.push(Token::Word(word));
        } else if c.is_ascii_digit() {
            let mut word = String::new();
            while i < chars.len() && chars[i].is_ascii_digit() {
                word.push(chars[i]);
                i += 1;
            }
            let num = word.parse::<u64>().ok()?;
            tokens.push(Token::Num(num))
        } else if c == '\'' || c == '"' {
            // a string can use either quote, and ends at the same kind it started with
            let quote = c;
            i += 1;
            let mut word = String::new();
            while i < chars.len() && chars[i] != quote {
                word.push(chars[i]);
                i += 1;
            }
            if i == chars.len() {
                // ran off the end, so the quote was never closed
                return None;
            }
            i += 1;
            tokens.push(Token::Str(word))
        } else {
            return None;
        }
    }
    Some(tokens)
}

const PROCESS_COLUMNS: &[&str] = &["time", "pid", "name", "user"];
const CONNECTION_COLUMNS: &[&str] = &["time", "pid", "name", "user", "remote_ip", "remote_port"];
// every column of every table, for messages about a statement that didn't parse
const COLUMNS: &[&str] = CONNECTION_COLUMNS;

pub fn columns_of(table: &str) -> &'static [&'static str] {
    if table == "connections" {
        CONNECTION_COLUMNS
    } else {
        PROCESS_COLUMNS
    }
}

fn is_number_column(column: &str) -> bool {
    matches!(column, "time" | "pid" | "remote_port")
}
const KEYWORDS: &[&str] = &[
    "RECORD", "SELECT", "FROM", "WHERE", "AND", "FOR", "DURING", "LAST", "SECOND", "SECONDS",
    "MINUTE", "MINUTES", "HOUR", "HOURS", "DAY", "DAYS", "GROUP", "BY", "ORDER", "ASC", "DESC",
    "LIMIT", "COUNT",
];

pub fn op_text(op: Op) -> &'static str {
    match op {
        Op::Eq => "=",
        Op::Ne => "!=",
        Op::Lt => "<",
        Op::Gt => ">",
        Op::Le => "<=",
        Op::Ge => ">=",
    }
}

// the grammar only, names and meaning are checked after
fn parse_grammar(text: &str) -> Option<Stmt> {
    let tokens = tokenize(text)?;
    let mut p = Parser { tokens, pos: 0 };

    let stmt = if p.peek() == Some(Token::Word("RECORD".to_string())) {
        Stmt::Record(p.parse_record()?)
    } else {
        Stmt::Select(p.parse_select()?)
    };

    if p.pos != p.tokens.len() {
        return None;
    }
    Some(stmt)
}

pub fn parse(text: &str) -> Option<Stmt> {
    let stmt = parse_grammar(text)?;
    check(&stmt).ok()?;
    Some(stmt)
}

fn unknown_column(column: &str, table: &str) -> String {
    format!(
        "unknown column '{}', the columns of {} are {}",
        column,
        table,
        columns_of(table).join(", ")
    )
}

fn check_table(table: &str) -> Result<(), String> {
    if table != "processes" && table != "connections" {
        return Err(format!(
            "unknown table '{}', the tables are processes and connections",
            table
        ));
    }
    Ok(())
}

fn check_column(column: &str, table: &str) -> Result<(), String> {
    if columns_of(table).contains(&column) {
        Ok(())
    } else {
        Err(unknown_column(column, table))
    }
}

fn check_cond(c: &Cond, table: &str) -> Result<(), String> {
    check_column(&c.column, table)?;
    if matches!(c.op, Op::Lt | Op::Gt | Op::Le | Op::Ge) {
        let op = op_text(c.op);
        if !is_number_column(&c.column) {
            return Err(format!("{} is text, so it only works with = and !=", c.column));
        }
        if c.value.parse::<u64>().is_err() {
            return Err(format!(
                "{} {} needs a whole number, like {} {} 100",
                c.column, op, c.column, op
            ));
        }
    }
    Ok(())
}

// what the grammar can't catch: unknown names, and clauses that don't fit together
fn check(stmt: &Stmt) -> Result<(), String> {
    match stmt {
        Stmt::Record(r) => {
            check_table(&r.table)?;
            for c in &r.conds {
                check_cond(c, &r.table)?;
                if c.column == "remote_ip" {
                    return Err("RECORD can't filter on remote_ip, record and use WHERE remote_ip in a SELECT".to_string());
                }
                if c.column == "time" {
                    return Err("time can't be filtered while recording, use DURING or WHERE time in a SELECT".to_string());
                }
                if c.op != Op::Eq {
                    return Err(format!(
                        "RECORD only filters with =, put {} {} in a SELECT instead",
                        c.column,
                        op_text(c.op)
                    ));
                }
            }
            for (i, column) in r.group_by.iter().enumerate() {
                let port = r.table == "connections" && column == "remote_port";
                if column != "name" && column != "user" && !port {
                    let allowed = if r.table == "connections" {
                        "name, user or remote_port"
                    } else {
                        "name or user"
                    };
                    return Err(format!(
                        "RECORD COUNT(*) can group by {}, not {}",
                        allowed, column
                    ));
                }
                if r.group_by[..i].contains(column) {
                    return Err(format!("{} is in GROUP BY twice", column));
                }
            }
            Ok(())
        }
        Stmt::Select(s) => {
            check_table(&s.table)?;
            for c in &s.conds {
                check_cond(c, &s.table)?;
            }
            for column in s.columns.iter().chain(&s.group_by) {
                if column != "count" {
                    check_column(column, &s.table)?;
                }
            }
            if s.group_by.iter().any(|c| c == "count") {
                return Err("GROUP BY takes columns, not COUNT(*)".to_string());
            }
            if s.during == Some(0) {
                return Err("DURING LAST needs a time above 0, like DURING LAST 10 MINUTES".to_string());
            }
            let grouped = !s.group_by.is_empty() || s.columns.iter().any(|c| c == "count");
            if grouped {
                for column in &s.columns {
                    if column != "count" && !s.group_by.contains(column) {
                        return Err(format!(
                            "{} is not in GROUP BY, so a group has many of them: add it to GROUP BY or drop it",
                            column
                        ));
                    }
                }
            }
            if let Some(order) = &s.order_by {
                let column = &order.column;
                if grouped && column != "count" && !s.group_by.contains(column) {
                    return Err(format!(
                        "with GROUP BY you can only ORDER BY a grouped column or COUNT(*), not {}",
                        column
                    ));
                }
                if !grouped && column == "count" {
                    return Err("ORDER BY COUNT(*) needs COUNT(*) or GROUP BY in the SELECT".to_string());
                }
                if column != "count" {
                    check_column(column, &s.table)?;
                }
            }
            Ok(())
        }
    }
}

// explains why parse() said no, in words a user can act on
pub fn diagnose(text: &str) -> String {
    let tokens = match tokenize(text) {
        Some(tokens) => tokens,
        None => {
            return "could not read that: look for an unclosed quote or a character SysQL does not use, like ; or #".to_string();
        }
    };
    if let Some(stmt) = parse_grammar(text)
        && let Err(why) = check(&stmt)
    {
        return why;
    }
    let word = |i: usize| match tokens.get(i) {
        Some(Token::Word(w)) => Some(w.as_str()),
        _ => None,
    };
    if !matches!(word(0), Some("RECORD") | Some("SELECT")) {
        return "a statement starts with RECORD or SELECT, try \\help".to_string();
    }
    for i in 0..tokens.len() {
        if matches!(word(i), Some("RECORD") | Some("FROM"))
            && let Some(table) = word(i + 1)
            && table != "processes"
            && table != "connections"
            && !KEYWORDS.contains(&table)
        {
            return format!(
                "unknown table '{}', the tables are processes and connections",
                table
            );
        }
        if matches!(tokens.get(i + 1), Some(Token::Equals) | Some(Token::Op(_)))
            && let Some(column) = word(i)
            && !COLUMNS.contains(&column)
        {
            return format!("unknown column '{}'", column);
        }
        if matches!(word(i), Some("GROUP") | Some("ORDER")) && word(i + 1) != Some("BY") {
            return format!("write {} BY", word(i).unwrap());
        }
        if word(i) == Some("DURING")
            && !(word(i + 1) == Some("LAST")
                && matches!(tokens.get(i + 2), Some(Token::Num(_)))
                && word(i + 3).is_some_and(|u| unit_seconds(u).is_some()))
        {
            return "DURING needs LAST, a number and a unit, like DURING LAST 10 MINUTES".to_string();
        }
    }
    if word(0) == Some("SELECT") {
        let mut i = 1;
        while i < tokens.len() && word(i) != Some("FROM") {
            if let Some(column) = word(i)
                && column != "COUNT"
                && !COLUMNS.contains(&column)
            {
                return format!("unknown column '{}'", column);
            }
            i += 1;
        }
    }
    if word(0) == Some("RECORD")
        && word(1) != Some("COUNT")
        && tokens.contains(&Token::Word("GROUP".to_string()))
    {
        return "to count in the kernel write RECORD COUNT(*) FROM processes ... GROUP BY name FOR seconds".to_string();
    }
    if word(0) == Some("RECORD") && !tokens.contains(&Token::Word("FOR".to_string())) {
        return "RECORD needs FOR <seconds> at the end, so it knows when to stop".to_string();
    }
    "that doesn't match the grammar, the shapes are:\n  RECORD table [WHERE column = value [AND ...]] FOR seconds\n  RECORD COUNT(*) FROM table [WHERE ...] [GROUP BY ...] FOR seconds\n  SELECT columns FROM table [DURING LAST n MINUTES] [WHERE ...] [GROUP BY ...] [ORDER BY column [DESC]] [LIMIT n]".to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use Token::*;

    #[test]
    fn test_tokenize() {
        assert_eq!(
            tokenize("RECORD processes WHERE name = 'curl' FOR 60"),
            Some(vec![
                Word("RECORD".to_string()),
                Word("processes".to_string()),
                Word("WHERE".to_string()),
                Word("name".to_string()),
                Equals,
                Str("curl".to_string()),
                Word("FOR".to_string()),
                Num(60),
            ])
        );
        assert_eq!(tokenize("name = 'oops"), None);
        assert_eq!(tokenize("\"curl\""), Some(vec![Str("curl".to_string())]));
        assert_eq!(tokenize("'curl\""), None);
        assert_eq!(tokenize("pid = 4; ls"), None);
    }

    #[test]
    fn test_helpers() {
        let mut p = Parser {
            tokens: tokenize("FROM processes = 'curl' 60").unwrap(),
            pos: 0,
        };
        assert_eq!(p.expect(Token::Word("FROM".to_string())), Some(()));
        assert_eq!(p.word(), Some("processes".to_string()));
        assert_eq!(p.expect(Token::Equals), Some(()));
        assert_eq!(p.value(), Some("curl".to_string()));
        assert_eq!(p.num(), Some(60));
        assert_eq!(p.num(), None);
    }

    #[test]
    fn test_conds() {
        let mut p = Parser {
            tokens: tokenize("name = 'curl' AND pid = 42 FOR 60").unwrap(),
            pos: 0,
        };
        assert_eq!(
            p.parse_conds(),
            Some(vec![
                Cond {
                    column: "name".to_string(),
                    op: crate::ast::Op::Eq,
                    value: "curl".to_string()
                },
                Cond {
                    column: "pid".to_string(),
                    op: crate::ast::Op::Eq,
                    value: "42".to_string()
                },
            ])
        );
        assert_eq!(p.peek(), Some(Token::Word("FOR".to_string())));

        let mut bad = Parser {
            tokens: tokenize("name = AND").unwrap(),
            pos: 0,
        };
        assert_eq!(bad.parse_conds(), None);
    }
}

#[test]
fn test_record_select() {
    let mut p = Parser {
        tokens: tokenize("RECORD processes FOR 60").unwrap(),
        pos: 0,
    };
    assert_eq!(
        p.parse_record(),
        Some(Record {
            table: "processes".to_string(),
            conds: vec![],
            seconds: 60,
            count: false,
            group_by: vec![],
        })
    );

    let mut p = Parser {
        tokens: tokenize("SELECT pid, name FROM processes WHERE user = 'root'").unwrap(),
        pos: 0,
    };
    assert_eq!(
        p.parse_select(),
        Some(Select {
            columns: vec!["pid".to_string(), "name".to_string()],
            table: "processes".to_string(),
            during: None,
            conds: vec![Cond {
                column: "user".to_string(),
                op: Op::Eq,
                value: "root".to_string()
            }],
            group_by: vec![],
            order_by: None,
            limit: None,
        })
    );

    let mut p = Parser {
        tokens: tokenize("SELECT * FROM processes").unwrap(),
        pos: 0,
    };
    assert_eq!(p.parse_select().unwrap().columns.len(), 4);

    let mut p = Parser {
        tokens: tokenize("RECORD processes WHERE name = 'curl'").unwrap(),
        pos: 0,
    };
    assert_eq!(p.parse_record(), None);
}

#[cfg(test)]
mod edge_tests {
    use super::*;

    fn parser(text: &str) -> Parser {
        Parser {
            tokens: tokenize(text).unwrap(),
            pos: 0,
        }
    }

    // a WHERE, AND, or comma with nothing after it is rejected
    #[test]
    fn test_dangling() {
        assert_eq!(
            parser("SELECT pid FROM processes WHERE").parse_select(),
            None
        );
        assert_eq!(
            parser("SELECT pid FROM processes WHERE name = 'curl' AND").parse_select(),
            None
        );
        assert_eq!(parser("SELECT pid, FROM processes").parse_select(), None);
        assert_eq!(parser("RECORD processes WHERE FOR 60").parse_record(), None);
    }

    // keywords work in any case but must be in the right order, and spacing does not matter
    #[test]
    fn test_order_and_spacing() {
        assert!(parser("record processes for 60").parse_record().is_some());
        assert_eq!(parser("RECORD FOR 60").parse_record(), None);
        assert_eq!(parser("SELECT FROM processes").parse_select(), None);
        assert_eq!(
            parser("  SELECT   pid,name FROM processes WHERE pid = 42 ").parse_select(),
            Some(Select {
                columns: vec!["pid".to_string(), "name".to_string()],
                table: "processes".to_string(),
                during: None,
                conds: vec![Cond {
                    column: "pid".to_string(),
                    op: Op::Eq,
                    value: "42".to_string()
                }],
                group_by: vec![],
                order_by: None,
                limit: None,
            })
        );
    }

    // parse() has to reject leftover tokens and names that don't exist
    #[test]
    fn test_parse_step5() {
        assert_eq!(parse("SELECT pid FROM processes banana"), None);
        assert_eq!(parse("RECORD processes FOR 60 60"), None);
        assert_eq!(parse("RECORD bananas FOR 60"), None);
        assert_eq!(parse("SELECT color FROM processes"), None);
        assert_eq!(parse("SELECT pid FROM processes WHERE shoe = 'red'"), None);
        assert_eq!(parse(""), None);
        assert!(
            parse("RECORD processes WHERE name = 'curl' AND user = 'root' FOR 86400").is_some()
        );
    }
}

#[cfg(test)]
mod clause_tests {
    use super::*;

    fn select(text: &str) -> Select {
        match parse(text) {
            Some(Stmt::Select(s)) => s,
            other => panic!("not a SELECT: {} gave {:?}", text, other),
        }
    }

    #[test]
    fn test_operators() {
        assert_eq!(
            tokenize("< > <= >= != ="),
            Some(vec![
                Token::Op(Op::Lt),
                Token::Op(Op::Gt),
                Token::Op(Op::Le),
                Token::Op(Op::Ge),
                Token::Op(Op::Ne),
                Token::Equals,
            ])
        );
        assert_eq!(tokenize("pid ! 5"), None);
        assert_eq!(tokenize("pid>5"), tokenize("pid > 5"));
        let s = select("SELECT pid FROM processes WHERE pid >= 10 AND name != 'ls' AND time < 5");
        let ops: Vec<Op> = s.conds.iter().map(|c| c.op).collect();
        assert_eq!(ops, vec![Op::Ge, Op::Ne, Op::Lt]);
        assert_eq!(s.conds[0].value, "10");
    }

    // < and > only make sense on numbers
    #[test]
    fn test_operator_rules() {
        assert!(parse("SELECT * FROM processes WHERE name < 'b'").is_none());
        assert!(parse("SELECT * FROM processes WHERE user >= 'root'").is_none());
        assert!(parse("SELECT * FROM processes WHERE pid > 'x'").is_none());
        assert!(parse("SELECT * FROM processes WHERE pid > '42'").is_some());
        assert!(parse("SELECT * FROM processes WHERE user != 'root'").is_some());
        assert!(parse("SELECT * FROM processes WHERE time >= 0").is_some());
    }

    // RECORD stays = only, and cannot filter on time
    #[test]
    fn test_record_rules() {
        assert!(parse("RECORD processes WHERE pid > 5 FOR 5").is_none());
        assert!(parse("RECORD processes WHERE name != 'ls' FOR 5").is_none());
        assert!(parse("RECORD processes WHERE time = 5 FOR 5").is_none());
        assert!(parse("RECORD processes WHERE pid = 5 FOR 5").is_some());
        assert!(parse("RECORD processes DURING LAST 5 MINUTES FOR 5").is_none());
    }

    #[test]
    fn test_during() {
        assert_eq!(select("SELECT * FROM processes DURING LAST 10 MINUTES").during, Some(600));
        assert_eq!(select("SELECT * FROM processes during last 1 hour").during, Some(3600));
        assert_eq!(select("SELECT * FROM processes DURING LAST 30 SECONDS").during, Some(30));
        assert_eq!(select("SELECT * FROM processes DURING LAST 2 DAYS").during, Some(172800));
        let s = select("SELECT name FROM processes DURING LAST 5 MINUTES WHERE user = 'root'");
        assert_eq!((s.during, s.conds.len()), (Some(300), 1));
        assert!(parse("SELECT * FROM processes DURING LAST 0 MINUTES").is_none());
        assert!(parse("SELECT * FROM processes DURING LAST 5 WEEKS").is_none());
        assert!(parse("SELECT * FROM processes DURING LAST MINUTES").is_none());
        assert!(parse("SELECT * FROM processes DURING 5 MINUTES").is_none());
        // too big to count in seconds
        assert!(parse("SELECT * FROM processes DURING LAST 18446744073709551615 DAYS").is_none());
        // it goes before WHERE, like in the proposal
        assert!(parse("SELECT * FROM processes WHERE pid = 1 DURING LAST 5 MINUTES").is_none());
    }

    #[test]
    fn test_count_and_group_by() {
        let s = select("SELECT name, COUNT(*) FROM processes GROUP BY name");
        assert_eq!(s.columns, vec!["name", "count"]);
        assert_eq!(s.group_by, vec!["name"]);
        assert_eq!(select("SELECT count(*) FROM processes").columns, vec!["count"]);
        assert_eq!(select("SELECT COUNT ( * ) FROM processes").columns, vec!["count"]);
        assert_eq!(select("SELECT name, user, COUNT(*) FROM processes GROUP BY name, user").group_by.len(), 2);
        assert!(parse("SELECT name FROM processes GROUP BY name").is_some());
        assert!(parse("SELECT COUNT(*), name FROM processes GROUP BY name").is_some());
        // a column outside GROUP BY has many values per group
        assert!(parse("SELECT name, pid, COUNT(*) FROM processes GROUP BY name").is_none());
        assert!(parse("SELECT name, COUNT(*) FROM processes").is_none());
        assert!(parse("SELECT * FROM processes GROUP BY name").is_none());
        assert!(parse("SELECT COUNT(*) FROM processes GROUP BY count").is_none());
        assert!(parse("SELECT COUNT(*) FROM processes GROUP BY shoe").is_none());
        assert!(parse("SELECT COUNT FROM processes").is_none());
        assert!(parse("SELECT COUNT(pid) FROM processes").is_none());
        assert!(parse("SELECT name, COUNT(*) FROM processes GROUP name").is_none());
    }

    #[test]
    fn test_order_by_and_limit() {
        let s = select("SELECT name FROM processes ORDER BY time DESC LIMIT 5");
        assert_eq!(s.order_by, Some(Order { column: "time".to_string(), desc: true }));
        assert_eq!(s.limit, Some(5));
        let asc = select("SELECT name FROM processes ORDER BY pid ASC");
        assert!(!asc.order_by.unwrap().desc);
        let by = |text: &str| select(text).order_by.unwrap().column;
        assert_eq!(by("SELECT name, COUNT(*) FROM processes GROUP BY name ORDER BY COUNT(*) DESC"), "count");
        assert_eq!(by("SELECT name, COUNT(*) FROM processes GROUP BY name ORDER BY count DESC"), "count");
        // sorting by the count is fine even if the count isn't shown
        assert!(parse("SELECT name FROM processes GROUP BY name ORDER BY count DESC").is_some());
        assert_eq!(select("SELECT * FROM processes LIMIT 0").limit, Some(0));
        assert!(parse("SELECT name, COUNT(*) FROM processes GROUP BY name ORDER BY pid").is_none());
        assert!(parse("SELECT name FROM processes ORDER BY count").is_none());
        assert!(parse("SELECT name FROM processes ORDER BY shoe").is_none());
        assert!(parse("SELECT name FROM processes ORDER time").is_none());
        assert!(parse("SELECT name FROM processes LIMIT").is_none());
        assert!(parse("SELECT name FROM processes LIMIT 'five'").is_none());
        assert!(parse("SELECT name FROM processes LIMIT 5 ORDER BY pid").is_none());
        assert!(parse("SELECT name FROM processes ORDER BY pid DESC ASC").is_none());
    }

    // every clause at once, in order
    #[test]
    fn test_everything() {
        let s = select(
            "SELECT user, COUNT(*) FROM processes DURING LAST 1 HOUR WHERE pid > 100 AND name != 'bash' GROUP BY user ORDER BY COUNT(*) DESC LIMIT 3",
        );
        assert_eq!(s.during, Some(3600));
        assert_eq!(s.conds.len(), 2);
        assert_eq!(s.group_by, vec!["user"]);
        assert_eq!(s.limit, Some(3));
    }

    // the messages say what to fix
    #[test]
    fn test_diagnose_new_clauses() {
        let says = |text: &str, part: &str| {
            let why = diagnose(text);
            assert!(why.contains(part), "{} gave: {}", text, why);
        };
        says("SELECT * FROM processes WHERE name > 'a'", "only works with = and !=");
        says("SELECT * FROM processes WHERE pid > 'x'", "needs a whole number");
        says("RECORD processes WHERE pid > 5 FOR 5", "RECORD only filters with =");
        says("RECORD processes WHERE time = 5 FOR 5", "time can't be filtered while recording");
        says("SELECT name, pid, COUNT(*) FROM processes GROUP BY name", "pid is not in GROUP BY");
        says("SELECT name, COUNT(*) FROM processes GROUP BY name ORDER BY pid", "only ORDER BY a grouped column");
        says("SELECT name FROM processes ORDER BY count", "needs COUNT(*)");
        says("SELECT * FROM processes DURING LAST 0 MINUTES", "above 0");
        says("SELECT * FROM processes DURING LAST 5 WEEKS", "DURING needs LAST");
        says("SELECT * FROM processes GROUP name", "write GROUP BY");
        says("SELECT * FROM processes ORDER pid", "write ORDER BY");
        says("SELECT shoe, COUNT(*) FROM processes GROUP BY shoe", "unknown column 'shoe'");
        says("SELECT * FROM processes WHERE shoe > 5", "unknown column 'shoe'");
        says("SELECT * FROM processes WHERE pid = 1; ls", "unclosed quote");
        says("SELECT * FROM processes LIMIT 5 ORDER BY pid", "doesn't match the grammar");
        says("SELECT * FROM bananas", "unknown table 'bananas'");
    }

    // RECORD COUNT(*) counts in the kernel, grouped by name and/or user
    #[test]
    fn test_record_count() {
        let rec = |text: &str| match parse(text) {
            Some(Stmt::Record(r)) => r,
            other => panic!("not a RECORD: {} gave {:?}", text, other),
        };
        let r = rec("RECORD COUNT(*) FROM processes GROUP BY name FOR 15");
        assert!(r.count);
        assert_eq!(r.group_by, vec!["name"]);
        assert_eq!(r.seconds, 15);
        let r = rec("record count(*) from processes where user = 'root' group by user, name for 5");
        assert_eq!((r.conds.len(), r.group_by.clone()), (1, vec!["user".to_string(), "name".to_string()]));
        let r = rec("RECORD COUNT(*) FROM processes FOR 5");
        assert!(r.count && r.group_by.is_empty());
        assert!(!rec("RECORD processes FOR 5").count);

        assert!(parse("RECORD COUNT(*) FROM processes GROUP BY pid FOR 5").is_none());
        assert!(parse("RECORD COUNT(*) FROM processes GROUP BY time FOR 5").is_none());
        assert!(parse("RECORD COUNT(*) FROM processes GROUP BY name, name FOR 5").is_none());
        assert!(parse("RECORD COUNT(*) FROM processes WHERE time = 5 FOR 5").is_none());
        assert!(parse("RECORD COUNT(*) FROM processes WHERE pid > 5 FOR 5").is_none());
        assert!(parse("RECORD COUNT(*) FROM bananas FOR 5").is_none());
        assert!(parse("RECORD COUNT(*) processes FOR 5").is_none());
        assert!(parse("RECORD COUNT FROM processes FOR 5").is_none());
        assert!(parse("RECORD COUNT(*) FROM processes GROUP BY name").is_none());
        assert!(parse("RECORD processes GROUP BY name FOR 5").is_none());
        assert!(parse("RECORD COUNT(*) FROM processes FOR 5 GROUP BY name").is_none());
    }

    #[test]
    fn test_diagnose_record_count() {
        let says = |text: &str, part: &str| {
            let why = diagnose(text);
            assert!(why.contains(part), "{} gave: {}", text, why);
        };
        says("RECORD COUNT(*) FROM processes GROUP BY pid FOR 5", "group by name or user, not pid");
        says("RECORD COUNT(*) FROM processes GROUP BY name, name FOR 5", "twice");
        says("RECORD processes GROUP BY name FOR 5", "write RECORD COUNT(*) FROM processes");
        says("RECORD COUNT(*) FROM processes GROUP BY name", "FOR <seconds>");
    }

    // connections has two more columns, and its own rules
    #[test]
    fn test_connections() {
        let s = select("SELECT * FROM connections");
        assert_eq!(s.columns, vec!["time", "pid", "name", "user", "remote_ip", "remote_port"]);
        assert_eq!(select("SELECT * FROM processes").columns.len(), 4);
        assert!(parse("SELECT remote_ip FROM connections WHERE remote_port > 1000 AND remote_ip = '::1'").is_some());
        assert!(parse("SELECT remote_port, COUNT(*) FROM connections GROUP BY remote_port ORDER BY count DESC").is_some());
        assert!(parse("RECORD connections WHERE remote_port = 5432 FOR 60").is_some());
        assert!(parse("RECORD COUNT(*) FROM connections GROUP BY remote_port, name FOR 60").is_some());
        // columns belong to their table
        assert!(parse("SELECT remote_port FROM processes").is_none());
        assert!(parse("SELECT * FROM processes WHERE remote_ip = '1.2.3.4'").is_none());
        assert!(parse("RECORD COUNT(*) FROM processes GROUP BY remote_port FOR 5").is_none());
        // remote_ip is text, and can't be filtered in the kernel
        assert!(parse("SELECT * FROM connections WHERE remote_ip > '1.2.3.4'").is_none());
        assert!(parse("RECORD connections WHERE remote_ip = '1.2.3.4' FOR 5").is_none());
        assert!(parse("RECORD connections WHERE remote_port > 5 FOR 5").is_none());
        assert!(parse("RECORD COUNT(*) FROM connections GROUP BY remote_ip FOR 5").is_none());

        let says = |text: &str, part: &str| {
            let why = diagnose(text);
            assert!(why.contains(part), "{} gave: {}", text, why);
        };
        says("SELECT remote_port FROM processes", "the columns of processes are time, pid, name, user");
        says("RECORD connections WHERE remote_ip = '1.2.3.4' FOR 5", "can't filter on remote_ip");
        says("RECORD COUNT(*) FROM connections GROUP BY remote_ip FOR 5", "name, user or remote_port");
        says("SELECT * FROM sockets", "the tables are processes and connections");
    }
}
