//! 全体検索。グループ、リポジトリ、issue、pull request を横断して探す。
//!
//! 索引（FTS）は持たず `LIKE` で走査する。1台の PC で1人が使う規模なら十分速く、
//! 常駐メモリも DB の大きさも増えない。

use rusqlite::{Connection, ToSql};

/// 1種類あたりに返す件数の上限。
pub const LIMIT: usize = 50;
const MAX_TERMS: usize = 8;

#[derive(Debug, PartialEq)]
pub struct PlaceHit {
    pub full_path: String,
    pub description: String,
}

/// issue または pull request。
#[derive(Debug, PartialEq)]
pub struct ItemHit {
    pub repo_path: String,
    pub number: i64,
    pub title: String,
    /// `open` / `closed` / `merged`
    pub state: String,
    pub created_at: i64,
}

#[derive(Debug, Default)]
pub struct Results {
    pub groups: Vec<PlaceHit>,
    pub repos: Vec<PlaceHit>,
    pub issues: Vec<ItemHit>,
    pub pulls: Vec<ItemHit>,
    /// どれかの種類が上限で打ち切られた。
    pub truncated: bool,
}

#[cfg(test)]
impl Results {
    pub fn is_empty(&self) -> bool {
        self.groups.is_empty() && self.repos.is_empty() && self.issues.is_empty() && self.pulls.is_empty()
    }
}

/// 空白区切りの語を、`LIKE ... ESCAPE '\'` 用のパターンにする。
fn patterns(query: &str) -> Vec<String> {
    query
        .split_whitespace()
        .take(MAX_TERMS)
        .map(|term| {
            let mut pattern = String::with_capacity(term.len() + 2);
            pattern.push('%');
            for c in term.chars() {
                if matches!(c, '%' | '_' | '\\') {
                    pattern.push('\\');
                }
                pattern.push(c);
            }
            pattern.push('%');
            pattern
        })
        .collect()
}

/// 語ごとの条件を AND でつなぐ。`one_term` の中の `?` がその語のパターンに置き換わる。
fn all_terms(one_term: &str, terms: usize) -> String {
    (1..=terms)
        .map(|n| format!("({})", one_term.replace('?', &format!("?{n}"))))
        .collect::<Vec<_>>()
        .join(" AND ")
}

fn take<T>(mut rows: Vec<T>, truncated: &mut bool) -> Vec<T> {
    if rows.len() > LIMIT {
        rows.truncate(LIMIT);
        *truncated = true;
    }
    rows
}

fn places(conn: &Connection, table: &str, columns: &[&str], patterns: &[String]) -> rusqlite::Result<Vec<PlaceHit>> {
    let one_term = columns
        .iter()
        .map(|column| format!("{column} LIKE ? ESCAPE '\\'"))
        .collect::<Vec<_>>()
        .join(" OR ");
    let sql = format!(
        "SELECT full_path, description FROM {table} WHERE {} ORDER BY full_path LIMIT {}",
        all_terms(&one_term, patterns.len()),
        LIMIT + 1
    );
    let params: Vec<&dyn ToSql> = patterns.iter().map(|p| p as &dyn ToSql).collect();
    conn.prepare(&sql)?
        .query_map(params.as_slice(), |row| {
            Ok(PlaceHit {
                full_path: row.get(0)?,
                description: row.get(1)?,
            })
        })?
        .collect()
}

/// タイトル、本文、コメント（自動記録を除く）のどこかに語があれば一致とする。
/// open のものを先に、その中では新しい順に並べる。
fn items(conn: &Connection, table: &str, subject_column: &str, patterns: &[String]) -> rusqlite::Result<Vec<ItemHit>> {
    let one_term = format!(
        "t.title LIKE ? ESCAPE '\\' OR t.body LIKE ? ESCAPE '\\' OR EXISTS (\
            SELECT 1 FROM discussions d JOIN notes n ON n.discussion_id = d.id \
             WHERE d.{subject_column} = t.id AND n.system = 0 AND n.body LIKE ? ESCAPE '\\')"
    );
    // issue は、グループに立てたものもある。そのときは、グループのパスを場所として返す（URL の形は同じ）。
    let (place, from) = match table {
        "issues" => (
            "COALESCE(r.full_path, g.full_path)",
            "issues t LEFT JOIN repositories r ON r.id = t.repo_id LEFT JOIN groups g ON g.id = t.group_id".to_string(),
        ),
        _ => ("r.full_path", format!("{table} t JOIN repositories r ON r.id = t.repo_id")),
    };
    let sql = format!(
        "SELECT {place}, t.number, t.title, t.state, t.created_at \
           FROM {from} \
          WHERE {} ORDER BY t.state = 'open' DESC, t.id DESC LIMIT {}",
        all_terms(&one_term, patterns.len()),
        LIMIT + 1
    );
    let params: Vec<&dyn ToSql> = patterns.iter().map(|p| p as &dyn ToSql).collect();
    conn.prepare(&sql)?
        .query_map(params.as_slice(), |row| {
            Ok(ItemHit {
                repo_path: row.get(0)?,
                number: row.get(1)?,
                title: row.get(2)?,
                state: row.get(3)?,
                created_at: row.get(4)?,
            })
        })?
        .collect()
}

/// 空白で区切ったすべての語を含むものを探す。英字の大文字小文字は区別しない。
pub fn search(conn: &Connection, query: &str) -> rusqlite::Result<Results> {
    let patterns = patterns(query);
    if patterns.is_empty() {
        return Ok(Results::default());
    }
    let mut truncated = false;
    let groups = places(conn, "groups", &["full_path", "name", "description"], &patterns)?;
    let repos = places(conn, "repositories", &["full_path", "description"], &patterns)?;
    let issues = items(conn, "issues", "issue_id", &patterns)?;
    let pulls = items(conn, "pulls", "pull_id", &patterns)?;
    Ok(Results {
        groups: take(groups, &mut truncated),
        repos: take(repos, &mut truncated),
        issues: take(issues, &mut truncated),
        pulls: take(pulls, &mut truncated),
        truncated,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::discuss::{self, Subject};
    use crate::{db, model, pulls, tracker};

    fn setup() -> (Connection, i64) {
        let conn = db::open_in_memory();
        model::create_group(&conn, None, "acme", "Acme Corp", "Everything at 100%").unwrap();
        let group = model::group_by_path(&conn, "acme").unwrap().unwrap();
        model::create_repo(&conn, &group, "todo-cli", "Command line todo list", "main").unwrap();
        let repo = model::repo_by_path(&conn, "acme/todo-cli").unwrap().unwrap();
        (conn, repo.id)
    }

    #[test]
    fn issues_of_a_group_are_found_under_the_group() {
        let (conn, _) = setup();
        let group: i64 = conn.query_row("SELECT id FROM groups ORDER BY id LIMIT 1", [], |row| row.get(0)).unwrap();
        let path: String = conn.query_row("SELECT full_path FROM groups WHERE id = ?1", [group], |row| row.get(0)).unwrap();
        tracker::create_for(&conn, tracker::Owner::Group(group), "Across the zebra crossing", "", "ant").unwrap();
        let found = search(&conn, "zebra").unwrap();
        assert_eq!(found.issues.len(), 1);
        assert_eq!((found.issues[0].repo_path.as_str(), found.issues[0].number), (path.as_str(), 1));
    }

    #[test]
    fn finds_groups_and_repositories() {
        let (conn, _) = setup();
        let found = search(&conn, "ACME").unwrap();
        assert_eq!(found.groups.len(), 1);
        assert_eq!(found.repos[0].full_path, "acme/todo-cli");

        let found = search(&conn, "command todo").unwrap();
        assert!(found.groups.is_empty());
        assert_eq!(found.repos.len(), 1);
    }

    #[test]
    fn every_term_must_match_somewhere() {
        let (conn, repo_id) = setup();
        let number = tracker::create_issue(&conn, repo_id, "Crash on empty input", "Steps to reproduce", "ant").unwrap();
        let issue = tracker::issue(&conn, repo_id, number).unwrap().unwrap();
        discuss::start_discussion(&conn, Subject::Issue(issue.id), "ant", "Happens with unicode too").unwrap();

        // タイトル、本文、コメントにまたがっていてよい。
        let found = search(&conn, "crash reproduce unicode").unwrap();
        assert_eq!(found.issues.len(), 1);
        assert_eq!(found.issues[0].number, number);
        assert_eq!(found.issues[0].repo_path, "acme/todo-cli");

        assert!(search(&conn, "crash nowhere").unwrap().is_empty());
    }

    #[test]
    fn system_notes_are_not_searched() {
        let (conn, repo_id) = setup();
        let number = tracker::create_issue(&conn, repo_id, "Something", "", "ant").unwrap();
        let issue = tracker::issue(&conn, repo_id, number).unwrap().unwrap();
        tracker::set_issue_open(&conn, &issue, false, "ant").unwrap();
        assert!(search(&conn, "closed").unwrap().is_empty());
    }

    #[test]
    fn finds_pull_requests_and_lists_open_first() {
        let (conn, repo_id) = setup();
        let first = pulls::create(&conn, repo_id, "Add due dates", "", "ant", "feature/a", "main").unwrap();
        let second = pulls::create(&conn, repo_id, "Add due date parsing", "", "ant", "feature/b", "main").unwrap();
        let pull = pulls::get(&conn, repo_id, second).unwrap().unwrap();
        pulls::close(&conn, &pull, "ant", None).unwrap();

        let found = search(&conn, "due").unwrap();
        let numbers: Vec<i64> = found.pulls.iter().map(|hit| hit.number).collect();
        assert_eq!(numbers, [first, second]);
        assert_eq!(found.pulls[1].state, "closed");
    }

    #[test]
    fn wildcards_are_literal() {
        let (conn, _) = setup();
        assert_eq!(search(&conn, "100%").unwrap().groups.len(), 1);
        assert!(search(&conn, "1_0").unwrap().is_empty());
        assert!(search(&conn, "%").unwrap().repos.is_empty());
    }

    #[test]
    fn blank_query_finds_nothing() {
        let (conn, _) = setup();
        assert!(search(&conn, "   ").unwrap().is_empty());
    }

    #[test]
    fn long_result_lists_are_cut() {
        let (conn, repo_id) = setup();
        for n in 0..LIMIT + 5 {
            tracker::create_issue(&conn, repo_id, &format!("Flaky test {n}"), "", "ant").unwrap();
        }
        let found = search(&conn, "flaky").unwrap();
        assert_eq!(found.issues.len(), LIMIT);
        assert!(found.truncated);
    }
}
