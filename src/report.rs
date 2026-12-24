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
}

/// What one request, job or test ran, and which queries repeated.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct Report {
    /// Every query counted (transaction statements are left out).
    pub total_queries: usize,
    /// Repeated queries, the most frequent first.
    pub repeated: Vec<Repeated>,
}

impl Report {
    /// Whether any query repeated.
    #[must_use]
    pub fn has_repeated(&self) -> bool {
        !self.repeated.is_empty()
    }

    /// Build a report from recorded queries.
    ///
    /// A query is reported when the same SQL from the same call site ran **more than**
    /// `threshold` times. Queries whose SQL or location contains any of `except` are skipped.
    #[must_use]
    pub fn build(queries: &[Query], threshold: usize, except: &[String]) -> Self {
        let mut groups: HashMap<(String, String, String), (usize, Duration, usize)> =
            HashMap::new();
        let mut total = 0usize;
        for (order, query) in queries.iter().enumerate() {
            if is_transaction_control(&query.sql) {
                continue;
            }
            total += 1;
            let location = query.location();
            if except
                .iter()
                .filter(|e| !e.is_empty())
                .any(|e| query.sql.contains(e.as_str()) || location.contains(e.as_str()))
            {
                continue;
            }
            let entry = groups
                .entry((
                    location,
                    normalize_sql(&query.sql),
                    query.connection.clone(),
                ))
                .or_insert((0, Duration::ZERO, order));
            entry.0 += 1;
            entry.1 += query.elapsed;
        }
        let mut repeated: Vec<(usize, Repeated)> = groups
            .into_iter()
            .filter(|(_, (count, _, _))| *count > threshold)
            .map(|((location, sql, connection), (count, time, order))| {
                (
                    order,
                    Repeated {
                        location,
                        sql,
                        connection,
                        count,
                        total_micros: u64::try_from(time.as_micros()).unwrap_or(u64::MAX),
                    },
                )
            })
            .collect();
        repeated.sort_by(|a, b| b.1.count.cmp(&a.1.count).then(a.0.cmp(&b.0)));
        Self {
            total_queries: total,
            repeated: repeated.into_iter().map(|(_, r)| r).collect(),
        }
    }
}

impl fmt::Display for Report {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.repeated.is_empty() {
            return write!(f, "no repeated queries ({} queries)", self.total_queries);
        }
        writeln!(
            f,
            "{} repeated quer{} found ({} queries in total):",
            self.repeated.len(),
            if self.repeated.len() == 1 { "y" } else { "ies" },
            self.total_queries
        )?;
        for r in &self.repeated {
            writeln!(f, "  {}x at {}: {}", r.count, r.location, r.sql)?;
        }
        write!(
            f,
            "Load the rows once (eager load with `.with(..)`, `load_missing`, or one `WHERE .. IN` query) instead of querying inside a loop."
        )
    }
}

/// `BEGIN`, `COMMIT`, `ROLLBACK`, `SAVEPOINT` and `RELEASE` aren't N+1 queries.
fn is_transaction_control(sql: &str) -> bool {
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
}
