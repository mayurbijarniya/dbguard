//! What the user allows for one database, and which columns stay private.

use std::ops::ControlFlow;

use serde::{Deserialize, Serialize};
use sqlparser::{
    ast::{Expr, Query, SetExpr, Statement, TableFactor, Visit, Visitor},
    tokenizer::{Token, Tokenizer},
};

use crate::{
    Error, Result,
    check::{Checked, Dialect, Kind, parse, parser_for, plain},
    model::{ChangeSet, Rows, Value, plural},
};

pub const HIDDEN: &str = "(hidden by DBGuard)";

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Environment {
    Local,
    Development,
    /// A copy for one branch or pull request.
    Preview,
    Staging,
    Production,
}

/// Limits for agents. A missing value never means less protection than before.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default, rename_all = "camelCase")]
pub struct Rules {
    /// Block a change that touches more rows than this.
    pub max_rows: Option<u64>,
    /// Tables that agents can neither read nor change. `auth.*` is a whole schema.
    pub closed_tables: Vec<String>,
    /// Columns that agents never see, besides the ones that look like secrets.
    /// A star stands for any text, such as `*email*`.
    pub hidden_columns: Vec<String>,
    /// Hide columns with names such as `password` or `api_key`.
    pub hide_secrets: bool,
    /// How many rows agents can read in one hour.
    pub rows_per_hour: u64,
    /// Block migrations that delete data.
    pub block_loss: bool,
    /// Whatever deletes rows or columns needs a backup made by DBGuard.
    pub must_back_up: bool,
    /// Ask for Touch ID or the password, even if that is off for the others.
    pub ask_who: bool,
    /// Git branches whose migrations belong here. Empty means the usual names,
    /// such as `main`.
    pub branches: Vec<String>,
    /// Make a backup by itself after this many days.
    pub back_up_days: Option<u32>,
}

/// Whether `pattern`, where a star stands for any text, fits all of `text`.
pub(crate) fn fits(pattern: &str, text: &str) -> bool {
    let (pattern, text) = (pattern.to_lowercase(), text.to_lowercase());
    let Some((first, rest)) = pattern.split_once('*') else {
        return pattern == text;
    };
    let Some(mut left) = text.strip_prefix(first) else {
        return false;
    };
    let mut parts: Vec<_> = rest.split('*').collect();
    let last = parts.pop().unwrap_or_default();
    for part in parts {
        match left.find(part) {
            Some(at) => left = &left[at + part.len()..],
            None => return false,
        }
    }
    left.ends_with(last)
}

impl Default for Rules {
    fn default() -> Self {
        Self {
            max_rows: None,
            closed_tables: Vec::new(),
            hidden_columns: Vec::new(),
            hide_secrets: true,
            rows_per_hour: 1000,
            block_loss: false,
            must_back_up: false,
            ask_who: false,
            branches: Vec::new(),
            back_up_days: None,
        }
    }
}

fn blocked<T>(message: impl Into<String>) -> Result<T> {
    Err(Error::Blocked(message.into()))
}

/// `userApiKey` and `user_api_key` as `["user", "api", "key"]`.
fn words(name: &str) -> Vec<String> {
    let mut words = vec![String::new()];
    let mut was_lower = false;
    for c in name.chars() {
        let new = !c.is_alphanumeric() || (c.is_uppercase() && was_lower);
        if new && words.last().is_some_and(|w| !w.is_empty()) {
            words.push(String::new());
        }
        if c.is_alphanumeric()
            && let Some(word) = words.last_mut()
        {
            word.extend(c.to_lowercase());
        }
        was_lower = c.is_lowercase() || c.is_ascii_digit();
    }
    words
}

fn looks_secret(name: &str) -> bool {
    const ONE: &[&str] = &[
        "password",
        "passwd",
        "passphrase",
        "pwd",
        "secret",
        "token",
        "ssn",
        "cvv",
        "cvc",
        "salt",
        "apikey",
        "otp",
        "iban",
    ];
    const TWO: &[[&str; 2]] = &[
        ["api", "key"],
        ["private", "key"],
        ["access", "key"],
        ["secret", "key"],
        ["encryption", "key"],
        ["card", "number"],
        ["credit", "card"],
        ["recovery", "code"],
        ["backup", "codes"],
    ];
    let words = words(name);
    words.iter().any(|w| ONE.contains(&w.as_str()))
        || words.windows(2).any(|w| TWO.iter().any(|t| w == t))
}

impl Rules {
    /// Tidies up what the user typed.
    pub fn clean(mut self) -> Self {
        for list in [
            &mut self.closed_tables,
            &mut self.hidden_columns,
            &mut self.branches,
        ] {
            for name in list.iter_mut() {
                *name = name.trim().to_owned();
            }
            list.retain(|name| !name.is_empty());
            list.dedup();
        }
        self.back_up_days = self.back_up_days.map(|days| days.max(1));
        self
    }

    /// Whether these rules allow agents anything that `old` did not.
    pub fn loosen(&self, old: &Rules) -> bool {
        let gone = |new: &[String], old: &[String]| old.iter().any(|o| !new.contains(o));
        let most = |rules: &Rules| rules.max_rows.unwrap_or(u64::MAX);
        most(self) > most(old)
            || gone(&self.closed_tables, &old.closed_tables)
            || gone(&self.hidden_columns, &old.hidden_columns)
            || self.rows_per_hour > old.rows_per_hour
            || (old.hide_secrets && !self.hide_secrets)
            || (old.block_loss && !self.block_loss)
            || (old.must_back_up && !self.must_back_up)
            || (old.ask_who && !self.ask_who)
            || gone(&old.branches, &self.branches)
    }

    pub fn is_hidden(&self, column: &str) -> bool {
        self.hidden_columns.iter().any(|c| fits(c, column))
            || (self.hide_secrets && looks_secret(column))
    }

    /// Whether migrations from this branch are expected here.
    pub fn is_home_of(&self, branch: &str) -> bool {
        match self.branches.is_empty() {
            true => crate::project::is_main(branch),
            false => self.branches.iter().any(|b| fits(b, branch)),
        }
    }

    fn hides_nothing(&self) -> bool {
        self.hidden_columns.is_empty() && !self.hide_secrets
    }

    fn is_closed(&self, table: &str) -> bool {
        let table = table.to_lowercase();
        let short = table.rsplit('.').next().unwrap_or_default();
        self.closed_tables.iter().any(|closed| {
            let closed = closed.to_lowercase();
            match closed.strip_suffix(".*") {
                Some(schema) => table
                    .strip_prefix(schema)
                    .is_some_and(|rest| rest.starts_with('.')),
                None => closed == table || (!closed.contains('.') && closed == short),
            }
        })
    }

    pub fn open_table(&self, table: &str) -> Result<()> {
        if self.is_closed(table) {
            return blocked(format!("The user closed the table {table} for agents."));
        }
        Ok(())
    }

    /// Before a statement runs anywhere.
    pub fn allow(&self, change: &Checked) -> Result<()> {
        if let Some(table) = change.table() {
            self.open_table(&table)?;
        }
        for step in change.migration().iter().flat_map(|m| &m.steps) {
            for table in &step.tables {
                self.open_table(table)?;
            }
        }
        if change.kind() == Kind::Select {
            self.allow_read(change)?;
        }
        Ok(())
    }

    /// After the effect was measured.
    pub fn allow_effect(&self, effect: &ChangeSet) -> Result<()> {
        for table in &effect.tables {
            self.open_table(&table.table)?;
        }
        let mut rows: u64 = effect.tables.iter().map(|t| t.rows.len() as u64).sum();
        if let Some(done) = &effect.migration {
            for change in &done.changes {
                let table = match change.table.as_str() {
                    "" => &change.name,
                    table => table,
                };
                self.open_table(table)?;
                if !change.before.is_empty() && change.kind == "table" {
                    self.open_table(&change.before)?;
                }
            }
            for loss in &done.lost {
                self.open_table(&loss.table)?;
                rows = rows.max(loss.count);
            }
            rows = rows.max(done.steps.iter().filter_map(|s| s.rows).sum());
            if self.block_loss && done.is_lossy() {
                return blocked(
                    "The user does not allow migrations that delete data in this database.",
                );
            }
        }
        match self.max_rows {
            Some(limit) if rows > limit => blocked(format!(
                "This touches {}. The user set a limit of {limit} for this database.",
                plural(rows, "row")
            )),
            _ => Ok(()),
        }
    }

    /// A hidden column may not be named at all, because a condition or another
    /// name for it would give its values away.
    fn allow_read(&self, query: &Checked) -> Result<()> {
        if self.hides_nothing() {
            return Ok(());
        }
        let private = |name: &str| {
            blocked(format!(
                "The column {name} is private, so it cannot be used when reading. Select the other \
                 columns by name, or use SELECT *."
            ))
        };
        if let Some(request) = query.request() {
            for part in [&request.filter, &request.sort] {
                if let Some(name) = self.hidden_key(part) {
                    return private(&name);
                }
            }
            return Ok(());
        }
        let Some(dialect) = query.dialect() else {
            return blocked("DBGuard could not check this for private columns.");
        };
        self.allow_sql(query.sql(), dialect)
            .and_then(|found| found.map_or(Ok(()), |name| private(&name)))
    }

    fn hidden_key(&self, value: &serde_json::Value) -> Option<String> {
        use serde_json::Value as Json;
        match value {
            Json::Object(fields) => fields.iter().find_map(|(key, value)| {
                key.split('.')
                    .find(|part| self.is_hidden(part))
                    .map(str::to_owned)
                    .or_else(|| self.hidden_key(value))
            }),
            Json::Array(list) => list.iter().find_map(|v| self.hidden_key(v)),
            // `$expr` names fields as "$password".
            Json::String(text) => text
                .strip_prefix('$')?
                .split('.')
                .find(|part| self.is_hidden(part))
                .map(str::to_owned),
            _ => None,
        }
    }

    /// Returns the hidden column that the query names, if there is one.
    fn allow_sql(&self, sql: &str, dialect: Dialect) -> Result<Option<String>> {
        let simpler = || {
            blocked(
                "Some columns are private, so only a simple SELECT from one table is possible, \
                 without a subquery or UNION.",
            )
        };
        // PostgreSQL can spell a name with codes instead of letters.
        if sql.to_lowercase().contains("u&") {
            return simpler();
        }
        let parser = parser_for(dialect);
        let unreadable = |_| Error::Blocked("DBGuard could not understand this SQL.".into());
        let statements = parse(parser, sql).map_err(|e| unreadable(e.to_string()))?;
        let [Statement::Query(query)] = statements.as_slice() else {
            return simpler();
        };
        let mut look = Look::default();
        if !matches!(query.body.as_ref(), SetExpr::Select(_)) || query.visit(&mut look).is_break() {
            return simpler();
        }
        let tokens = Tokenizer::new(parser, sql)
            .with_unescape(false)
            .tokenize()
            .map_err(|e| unreadable(e.to_string()))?;
        let reads_json = tokens.iter().any(|t| {
            matches!(
                t,
                Token::Arrow | Token::LongArrow | Token::HashArrow | Token::HashLongArrow
            )
        }) || sql.to_lowercase().contains("json");
        let mut table_seen = false;
        for token in &tokens {
            match token {
                Token::Word(word) => {
                    let name = plain(&sqlparser::ast::Ident {
                        value: word.value.clone(),
                        quote_style: word.quote_style,
                        span: sqlparser::tokenizer::Span::empty(),
                    });
                    if !self.is_hidden(&name) {
                        continue;
                    }
                    // Such a table may be named once, after FROM.
                    if look.tables.contains(&name) && !table_seen {
                        table_seen = true;
                        continue;
                    }
                    return Ok(Some(name));
                }
                Token::SingleQuotedString(text) if reads_json => {
                    let parts = text.split(|c: char| !(c.is_alphanumeric() || c == '_'));
                    if let Some(name) = parts.into_iter().find(|p| self.is_hidden(p)) {
                        return Ok(Some(name.to_owned()));
                    }
                }
                _ => {}
            }
        }
        // In PostgreSQL, the name of a table is also a value with all columns.
        let whole = |name: &&String| look.tables.contains(name) || look.aliases.contains(name);
        if let Some(name) = look.names.iter().find(whole) {
            return blocked(format!(
                "{name} means the whole row, which has private columns. Name the columns you need."
            ));
        }
        Ok(None)
    }

    /// Whether a text names a hidden column anywhere.
    pub fn names_hidden(&self, text: &str) -> bool {
        let is_part = |c: char| c.is_alphanumeric() || c == '_';
        !self.hides_nothing()
            && (text.split(|c| !is_part(c)).any(|word| self.is_hidden(word))
                || self.hidden_columns.iter().any(|c| {
                    !c.chars().all(is_part) && text.to_lowercase().contains(&c.to_lowercase())
                }))
    }

    /// Replaces the values of hidden columns, also inside JSON.
    pub fn hide(&self, rows: &mut Rows) {
        if self.hides_nothing() {
            return;
        }
        let hidden: Vec<bool> = rows.columns.iter().map(|c| self.is_hidden(c)).collect();
        for row in &mut rows.rows {
            for (value, hidden) in row.iter_mut().zip(&hidden) {
                match value {
                    Value::Null => {}
                    value if *hidden => *value = Value::Text(HIDDEN.into()),
                    Value::Text(text) if text.starts_with(['{', '[']) => {
                        if let Ok(mut json) = serde_json::from_str(text)
                            && self.hide_json(&mut json)
                        {
                            *text = json.to_string();
                        }
                    }
                    _ => {}
                }
            }
        }
    }

    fn hide_json(&self, value: &mut serde_json::Value) -> bool {
        use serde_json::Value as Json;
        let mut found = false;
        match value {
            Json::Object(fields) => {
                for (key, value) in fields {
                    if self.is_hidden(key) && !value.is_null() {
                        *value = Json::String(HIDDEN.into());
                        found = true;
                    } else {
                        found |= self.hide_json(value);
                    }
                }
            }
            Json::Array(list) => {
                for value in list {
                    found |= self.hide_json(value);
                }
            }
            _ => {}
        }
        found
    }
}

/// Collects names, and stops at anything but one plain SELECT from a table.
#[derive(Default)]
struct Look {
    queries: usize,
    tables: Vec<String>,
    aliases: Vec<String>,
    names: Vec<String>,
}

impl Visitor for Look {
    type Break = ();

    fn pre_visit_query(&mut self, _: &Query) -> ControlFlow<()> {
        self.queries += 1;
        match self.queries {
            1 => ControlFlow::Continue(()),
            _ => ControlFlow::Break(()),
        }
    }

    fn pre_visit_table_factor(&mut self, factor: &TableFactor) -> ControlFlow<()> {
        let TableFactor::Table { name, alias, .. } = factor else {
            return ControlFlow::Break(());
        };
        let last = name.0.last().and_then(|p| p.as_ident());
        self.tables.extend(last.map(plain));
        if let Some(alias) = alias {
            if !alias.columns.is_empty() {
                return ControlFlow::Break(()); // new names for the columns
            }
            self.aliases.push(plain(&alias.name));
        }
        ControlFlow::Continue(())
    }

    fn pre_visit_expr(&mut self, expr: &Expr) -> ControlFlow<()> {
        if let Expr::Identifier(name) = expr {
            self.names.push(plain(name));
        }
        ControlFlow::Continue(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::check::check;

    #[test]
    fn knows_names_of_secrets() {
        for name in [
            "password",
            "password_hash",
            "userPassword",
            "API_KEY",
            "apiKey",
            "stripeSecret",
            "refresh_token",
            "card_number",
            "ssn",
        ] {
            assert!(looks_secret(name), "{name}");
        }
        for name in [
            "name",
            "tokens_used",
            "key",
            "secretary",
            "passport",
            "card_id",
            "id",
        ] {
            assert!(!looks_secret(name), "{name}");
        }
    }

    #[test]
    fn private_columns_cannot_be_read_in_another_way() {
        let rules = Rules {
            hidden_columns: vec!["salary".into()],
            ..Rules::default()
        };
        let read = |sql: &str, dialect| rules.allow(&check(sql, dialect).unwrap());
        for dialect in [
            Dialect::Postgres,
            Dialect::Mysql,
            Dialect::Sqlite,
            Dialect::Mssql,
        ] {
            for sql in [
                "SELECT * FROM users",
                "SELECT id, name FROM users WHERE id > 3 ORDER BY name",
                "SELECT count(*) FROM users",
                "SELECT u.* FROM users AS u",
                "SELECT id FROM users WHERE name = 'my password'",
                "SELECT * FROM password_resets",
            ] {
                read(sql, dialect).unwrap_or_else(|e| panic!("{sql}: {e}"));
            }
            for sql in [
                "SELECT password FROM users",
                "SELECT Salary AS x FROM users",
                "SELECT u.password FROM users AS u",
                "SELECT upper(password) FROM users",
                "SELECT id FROM users WHERE password LIKE 'a%'",
                "SELECT id FROM users ORDER BY salary",
                "SELECT x.a FROM (SELECT * FROM users) AS x",
                "SELECT id FROM users UNION SELECT password FROM users",
                "SELECT id FROM users WHERE id IN (SELECT id FROM users)",
                "SELECT password_resets.id FROM password_resets",
            ] {
                assert!(read(sql, dialect).is_err(), "{dialect:?} allowed: {sql}");
            }
        }
        for sql in [
            "SELECT users FROM users",
            "SELECT u::text FROM users AS u",
            "SELECT \"password\" FROM users",
            "SELECT (users).password FROM users",
            "SELECT * FROM users AS u (a, b)",
            "SELECT data ->> 'password' FROM users",
            "SELECT json_extract(data, '$.password') FROM users",
            r#"SELECT U&"pass\0077ord" FROM users"#,
        ] {
            let refused = check(sql, Dialect::Postgres).and_then(|c| rules.allow(&c));
            assert!(refused.is_err(), "allowed: {sql}");
        }
    }

    #[test]
    fn hides_values_also_in_json() {
        let text = |t: &str| Value::Text(t.into());
        let mut rows = Rows {
            columns: vec!["id".into(), "password".into(), "data".into()],
            rows: vec![vec![
                1.into(),
                text("x1"),
                text(r#"{"a":[{"apiKey":"x2","b":1}],"token":null}"#),
            ]],
            truncated: false,
        };
        Rules::default().hide(&mut rows);
        let shown = serde_json::to_string(&rows).unwrap();
        assert!(!shown.contains("x1") && !shown.contains("x2"), "{shown}");
        assert!(shown.contains(r#"\"b\":1"#), "{shown}");
    }

    #[test]
    fn knows_which_rules_are_looser() {
        let old = Rules {
            max_rows: Some(10),
            closed_tables: vec!["a".into()],
            ask_who: true,
            ..Rules::default()
        };
        let with = |change: fn(&mut Rules)| {
            let mut new = old.clone();
            change(&mut new);
            new.loosen(&old)
        };
        assert!(!with(|_| {}));
        assert!(!with(|r| r.max_rows = Some(5)));
        assert!(!with(|r| r.closed_tables.push("b".into())));
        assert!(!with(|r| r.block_loss = true));
        assert!(with(|r| r.max_rows = None));
        assert!(with(|r| r.closed_tables.clear()));
        assert!(with(|r| r.hide_secrets = false));
        assert!(with(|r| r.rows_per_hour += 1));
        assert!(with(|r| r.ask_who = false));
    }

    #[test]
    fn closes_tables() {
        let rules = Rules {
            closed_tables: vec!["auth.*".into(), "Payments".into(), "a.b".into()],
            ..Rules::default()
        };
        for name in ["auth.users", "payments", "shop.payments", "a.b"] {
            assert!(rules.is_closed(name), "{name}");
        }
        for name in ["users", "authors", "auth", "b", "payments_old"] {
            assert!(!rules.is_closed(name), "{name}");
        }
        let drop = check("DROP TABLE payments", Dialect::Sqlite).unwrap();
        assert!(rules.allow(&drop).is_err());
    }
}
