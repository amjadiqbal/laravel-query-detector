//! Grouping recorded queries into a [`Report`].

use std::collections::HashMap;
use std::fmt;
use std::time::Duration;

use serde::Serialize;

/// One query that ran inside a detection scope.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Query {
    /// The SQL as sent, with placeholders.
    pub sql: String,
    /// The connection the query ran on.
    pub connection: String,
    /// The source file that built the query: the framework's reported location, or, when that
    /// points inside a dependency, the first application frame of a backtrace.
    pub file: String,
    /// The line in [`file`](Self::file).
    pub line: u32,
    /// The column in [`file`](Self::file).
    pub column: u32,
    /// How long the database took.
    pub elapsed: Duration,
    /// Bound values the app chose to show (`bind_visible`), in placeholder order. `None` for a
    /// value the listener can't see. Used only to tell exact duplicates apart.
    pub values: Vec<Option<String>>,
}

impl Query {
    /// `file:line:column`, with `/` as the path separator on every platform.
    #[must_use]
    pub fn location(&self) -> String {
        format!(
            "{}:{}:{}",
            self.file.replace('\\', "/"),
            self.line,
            self.column
        )
    }
}

/// What to report.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Rules {
    /// Report a query that ran **more than** this many times from one call site.
    pub threshold: usize,
    /// Skip queries whose SQL or `file:line` contains any of these.
    pub except: Vec<String>,
    /// Report each query slower than this. `None`: off.
    pub slow: Option<Duration>,
    /// Report when one scope runs more queries than this. `None`: off.
    pub budget: Option<usize>,
}

impl Default for Rules {
    fn default() -> Self {
        Self {
            threshold: 1,
            except: Vec::new(),
            slow: None,
            budget: None,
        }
    }
}

/// The same query that ran more than the threshold allows, from one line of code.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Repeated {
    /// Where the query was built, as `file:line:column`.
    pub location: String,
    /// The SQL (normalized: whitespace collapsed, placeholder lists folded).
    pub sql: String,
    /// The connection.
    pub connection: String,
    /// How many times it ran.
    pub count: usize,
    /// Total database time across all runs, in microseconds.
    pub total_micros: u64,
    /// A suggested fix, from the shape of the SQL.
    pub hint: String,
}

/// The same SQL with the same visible values, run more than once from one call site.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Duplicate {
    /// Where the query was built.
    pub location: String,
    /// The SQL.
    pub sql: String,
    /// The repeated values.
    pub values: Vec<String>,
    /// How many times it ran.
    pub count: usize,
}

/// A query slower than [`Rules::slow`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Slow {
    /// Where the query was built.
    pub location: String,
    /// The SQL.
    pub sql: String,
    /// How long it took, in microseconds.
    pub micros: u64,
}

/// What one request, job or test ran, and what looked wrong.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct Report {
    /// Every query counted (transaction statements are left out).
    pub total_queries: usize,
    /// Total database time of the counted queries, in microseconds.
    pub total_micros: u64,
    /// Repeated queries (N+1), the most frequent first.
    pub repeated: Vec<Repeated>,
    /// Exact duplicates (only for queries whose values the app made visible).
    pub duplicates: Vec<Duplicate>,
    /// Slow queries, the slowest first.
    pub slow: Vec<Slow>,
    /// The query budget, when one is set.
    pub budget: Option<usize>,
    /// Whether [`total_queries`](Self::total_queries) went over the budget.
    pub budget_exceeded: bool,
}

fn micros(d: Duration) -> u64 {
    u64::try_from(d.as_micros()).unwrap_or(u64::MAX)
}

impl Report {
    /// Whether any query repeated.
    #[must_use]
    pub fn has_repeated(&self) -> bool {
        !self.repeated.is_empty()
    }

    /// Whether anything was found: repeats, duplicates, slow queries or a blown budget.
    #[must_use]
    pub fn has_findings(&self) -> bool {
        !self.repeated.is_empty()
            || !self.duplicates.is_empty()
            || !self.slow.is_empty()
            || self.budget_exceeded
    }

    /// Build a report with only the repeated-query rule (`threshold` and `except`).
    #[must_use]
    pub fn build(queries: &[Query], threshold: usize, except: &[String]) -> Self {
        Self::build_with(
            queries,
            &Rules {
                threshold,
                except: except.to_vec(),
                ..Rules::default()
            },
        )
    }

    /// Build a report from recorded queries and every rule.
    #[must_use]
    pub fn build_with(queries: &[Query], rules: &Rules) -> Self {
        type Key = (String, String, String);
        let mut groups: HashMap<Key, (usize, Duration, usize)> = HashMap::new();
        let mut dupes: HashMap<(String, String, Vec<String>), (usize, usize)> = HashMap::new();
        let mut slow = Vec::new();
        let mut total = 0usize;
        let mut total_time = Duration::ZERO;
        for (order, query) in queries.iter().enumerate() {
            if is_transaction_control(&query.sql) {
                continue;
            }
            total += 1;
            total_time += query.elapsed;
            let location = query.location();
            if rules
                .except
                .iter()
                .filter(|e| !e.is_empty())
                .any(|e| query.sql.contains(e.as_str()) || location.contains(e.as_str()))
            {
                continue;
            }
            let sql = normalize_sql(&query.sql);
            if rules.slow.is_some_and(|limit| query.elapsed > limit) {
                slow.push(Slow {
                    location: location.clone(),
                    sql: sql.clone(),
                    micros: micros(query.elapsed),
                });
            }
            if !query.values.is_empty() && query.values.iter().all(Option::is_some) {
                let values = query.values.iter().flatten().cloned().collect();
                dupes
                    .entry((location.clone(), sql.clone(), values))
                    .or_insert((0, order))
                    .0 += 1;
            }
            let entry = groups
                .entry((location, sql, query.connection.clone()))
                .or_insert((0, Duration::ZERO, order));
            entry.0 += 1;
            entry.1 += query.elapsed;
        }
        let mut repeated: Vec<(usize, Repeated)> = groups
            .into_iter()
            .filter(|(_, (count, _, _))| *count > rules.threshold)
            .map(|((location, sql, connection), (count, time, order))| {
                let hint = hint(&sql);
                (
                    order,
                    Repeated {
                        location,
                        sql,
                        connection,
                        count,
                        total_micros: micros(time),
                        hint,
                    },
                )
            })
            .collect();
        repeated.sort_by(|a, b| b.1.count.cmp(&a.1.count).then(a.0.cmp(&b.0)));
        let mut duplicates: Vec<(usize, Duplicate)> = dupes
            .into_iter()
            .filter(|(_, (count, _))| *count > 1)
            .map(|((location, sql, values), (count, order))| {
                (
                    order,
                    Duplicate {
                        location,
                        sql,
                        values,
                        count,
                    },
                )
            })
            .collect();
        duplicates.sort_by(|a, b| b.1.count.cmp(&a.1.count).then(a.0.cmp(&b.0)));
        slow.sort_by_key(|s| std::cmp::Reverse(s.micros));
        Self {
            total_queries: total,
            total_micros: micros(total_time),
            repeated: repeated.into_iter().map(|(_, r)| r).collect(),
            duplicates: duplicates.into_iter().map(|(_, d)| d).collect(),
            slow,
            budget: rules.budget,
            budget_exceeded: rules.budget.is_some_and(|b| total > b),
        }
    }
}

/// A suggested fix for a repeated query, from the shape of its SQL.
#[must_use]
pub fn hint(sql: &str) -> String {
    let lower = sql.to_ascii_lowercase();
    let table = lower
        .split(" from ")
        .nth(1)
        .and_then(|rest| rest.split_whitespace().next())
        .map(|t| t.trim_matches(|c| c == '"' || c == '`' || c == '[' || c == ']'))
        .unwrap_or("");
    let filtered_column = lower.split(" where ").nth(1).and_then(|rest| {
        let column = rest.split_whitespace().next()?;
        let column = column
            .rsplit('.')
            .next()?
            .trim_matches(|c| c == '"' || c == '`' || c == '[' || c == ']' || c == '(');
        rest.contains(" = ?").then(|| column.to_owned())
    });
    let starts = |k: &str| lower.trim_start().starts_with(k);
    if starts("insert") {
        return "Insert all rows in one statement (a multi-row VALUES list) instead of one INSERT per row.".into();
    }
    if starts("update") || starts("delete") {
        return "Run one UPDATE/DELETE with `WHERE .. IN (..)` for all rows instead of one per row.".into();
    }
    match filtered_column.as_deref() {
        Some(column) if column.ends_with("_id") => {
            let relation = column.trim_end_matches("_id");
            format!(
                "Each row loads its `{table}` by `{column}`: eager load the relation with `.with(..)` \
                 on the parent query (or `load_missing`), so all `{table}` rows come in one query. \
                 The relation is likely the one that uses `{relation}_id`."
            )
        }
        Some("id") => format!(
            "Each row looks up one `{table}` by id: collect the ids and load them in one query \
             (`filter(..id.is_in(ids))`), or eager load the relation with `.with(..)`."
        ),
        _ if !table.is_empty() => format!(
            "The same `{table}` query runs once per item: load it once before the loop, or eager \
             load it with `.with(..)`."
        ),
        _ => "Run this query once before the loop instead of once per item.".into(),
    }
}

impl fmt::Display for Report {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if !self.has_findings() {
            return write!(f, "no query problems ({} queries)", self.total_queries);
        }
        let mut first = true;
        let mut sep = |f: &mut fmt::Formatter<'_>| -> fmt::Result {
            if !first {
                writeln!(f)?;
            }
            first = false;
            Ok(())
        };
        if !self.repeated.is_empty() {
            sep(f)?;
            write!(
                f,
                "{} repeated quer{} found ({} queries in total):",
                self.repeated.len(),
                if self.repeated.len() == 1 { "y" } else { "ies" },
                self.total_queries
            )?;
            for r in &self.repeated {
                write!(
                    f,
                    "\n  {}x at {}: {}\n    fix: {}",
                    r.count, r.location, r.sql, r.hint
                )?;
            }
        }
        if !self.duplicates.is_empty() {
            sep(f)?;
            write!(
                f,
                "{} exact duplicate quer{}:",
                self.duplicates.len(),
                if self.duplicates.len() == 1 {
                    "y"
                } else {
                    "ies"
                }
            )?;
            for d in &self.duplicates {
                write!(
                    f,
                    "\n  {}x at {}: {} with ({})",
                    d.count,
                    d.location,
                    d.sql,
                    d.values.join(", ")
                )?;
            }
        }
        if !self.slow.is_empty() {
            sep(f)?;
            write!(
                f,
                "{} slow quer{}:",
                self.slow.len(),
                if self.slow.len() == 1 { "y" } else { "ies" }
            )?;
            for s in &self.slow {
                write!(f, "\n  {} ms at {}: {}", s.micros / 1000, s.location, s.sql)?;
            }
        }
        if self.budget_exceeded {
            sep(f)?;
            write!(
                f,
                "query budget exceeded: {} queries, budget {}",
                self.total_queries,
                self.budget.unwrap_or_default()
            )?;
        }
        Ok(())
    }
}

/// `BEGIN`, `COMMIT`, `ROLLBACK`, `SAVEPOINT` and `RELEASE` aren't N+1 queries.
pub(crate) fn is_transaction_control(sql: &str) -> bool {
    let head = sql.split_whitespace().next().unwrap_or("");
    [
        "BEGIN",
        "COMMIT",
        "ROLLBACK",
        "SAVEPOINT",
        "RELEASE",
        "START",
    ]
    .iter()
    .any(|k| head.eq_ignore_ascii_case(k))
}

/// Collapse whitespace and fold placeholder lists, so `IN (?, ?)` and `IN (?, ?, ?)` group together.
/// Postgres-style `$1` placeholders become `?`.
#[must_use]
pub fn normalize_sql(sql: &str) -> String {
    let collapsed = sql.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut out = String::with_capacity(collapsed.len());
    let mut chars = collapsed.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '$' && chars.peek().is_some_and(char::is_ascii_digit) {
            while chars.peek().is_some_and(char::is_ascii_digit) {
                chars.next();
            }
            out.push('?');
        } else {
            out.push(c);
        }
    }
    loop {
        let next = ["?, ?", "?,?", "? ,?", "? , ?"]
            .iter()
            .fold(out.clone(), |acc, pat| acc.replace(pat, "?"));
        if next == out {
            return out;
        }
        out = next;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn q(sql: &str, line: u32) -> Query {
        Query {
            sql: sql.into(),
            connection: "primary".into(),
            file: "src/routes/posts.rs".into(),
            line,
            column: 9,
            elapsed: Duration::from_micros(100),
            values: Vec::new(),
        }
    }

    #[test]
    fn normalizes_placeholder_lists() {
        assert_eq!(
            normalize_sql("SELECT *  FROM t\n WHERE id IN (?, ?, ?)"),
            "SELECT * FROM t WHERE id IN (?)"
        );
        assert_eq!(
            normalize_sql("SELECT * FROM t WHERE id IN ($1, $2) AND a = $3"),
            "SELECT * FROM t WHERE id IN (?) AND a = ?"
        );
        assert_eq!(normalize_sql("SELECT '$x'"), "SELECT '$x'");
        assert_eq!(normalize_sql("SELECT ? , ?"), "SELECT ?");
    }

    #[test]
    fn groups_by_call_site_and_sql() {
        let queries = vec![
            q("SELECT * FROM posts", 3),
            q("SELECT * FROM users WHERE id = ?", 7),
            q("SELECT * FROM users WHERE id = ?", 7),
            q("SELECT * FROM users WHERE id = ?", 7),
            q("SELECT * FROM users WHERE id = ?", 12),
        ];
        let report = Report::build(&queries, 1, &[]);
        assert_eq!(report.total_queries, 5);
        assert_eq!(report.repeated.len(), 1);
        assert_eq!(report.repeated[0].count, 3);
        assert_eq!(report.repeated[0].location, "src/routes/posts.rs:7:9");
        assert_eq!(report.repeated[0].total_micros, 300);
        assert!(report.to_string().contains("3x at src/routes/posts.rs:7:9"));
    }

    #[test]
    fn threshold_and_except() {
        let queries = vec![q("SELECT 1", 1), q("SELECT 1", 1), q("SELECT 1", 1)];
        assert!(Report::build(&queries, 2, &[]).has_repeated());
        assert!(!Report::build(&queries, 3, &[]).has_repeated());
        assert!(!Report::build(&queries, 1, &["SELECT 1".into()]).has_repeated());
        assert!(!Report::build(&queries, 1, &["posts.rs:1".into()]).has_repeated());
        assert!(Report::build(&queries, 1, &[String::new()]).has_repeated());
    }

    #[test]
    fn skips_transaction_statements() {
        let queries = vec![
            q("BEGIN", 1),
            q("COMMIT", 1),
            q("begin", 1),
            q("SAVEPOINT a", 1),
        ];
        let report = Report::build(&queries, 1, &[]);
        assert_eq!(report.total_queries, 0);
        assert!(!report.has_repeated());
    }

    #[test]
    fn most_frequent_first() {
        let mut queries = vec![q("A", 1), q("A", 1)];
        queries.extend([q("B", 2), q("B", 2), q("B", 2)]);
        let report = Report::build(&queries, 1, &[]);
        assert_eq!(report.repeated[0].sql, "B");
        assert_eq!(report.repeated[1].sql, "A");
    }

    #[test]
    fn slow_budget_and_duplicates() {
        let mut a = q("SELECT * FROM users WHERE id = ?", 4);
        a.values = vec![Some("7".into())];
        let mut slow = q("SELECT * FROM reports", 9);
        slow.elapsed = Duration::from_millis(250);
        let queries = vec![a.clone(), a.clone(), slow];
        let rules = Rules {
            threshold: 5,
            slow: Some(Duration::from_millis(100)),
            budget: Some(2),
            ..Rules::default()
        };
        let report = Report::build_with(&queries, &rules);
        assert!(report.repeated.is_empty());
        assert_eq!(report.duplicates.len(), 1);
        assert_eq!(report.duplicates[0].values, vec!["7".to_owned()]);
        assert_eq!(report.slow.len(), 1);
        assert_eq!(report.slow[0].micros, 250_000);
        assert!(report.budget_exceeded);
        assert!(report.has_findings());
        let text = report.to_string();
        assert!(text.contains("exact duplicate"));
        assert!(text.contains("250 ms at src/routes/posts.rs:9:9"));
        assert!(text.contains("budget 2"));
    }

    #[test]
    fn hints_follow_the_sql_shape() {
        assert!(hint(r#"SELECT * FROM "comments" WHERE "post_id" = ?"#).contains("eager load"));
        assert!(hint(r#"SELECT * FROM "comments" WHERE "post_id" = ?"#).contains("post_id"));
        assert!(hint(r#"SELECT * FROM "users" WHERE "users"."id" = ? LIMIT 1"#).contains("is_in"));
        assert!(hint("INSERT INTO t (a) VALUES (?)").contains("multi-row"));
        assert!(hint("UPDATE t SET a = ? WHERE id = ?").contains("IN"));
        assert!(hint("SELECT 1").contains("once before the loop"));
        assert!(hint("SELECT COUNT(*) FROM settings").contains("`settings`"));
    }
}
