//! The search in the conversations of one project.
//!
//! A query is a list of terms. An entry matches when its text has each
//! term, without a difference between upper case and lower case. The
//! search gives one match for each exchange: the first entry that matches,
//! with the prompt and the last reply of the exchange.

use std::ops::{ControlFlow, Range};

use super::catalog::{Filter, Reader, Scan};
use super::model::{Author, Conversation, Entry, Problem, exchanges};
use super::text::one_line;

/// The longest snippet of a match, in characters.
const SNIPPET_MAX: usize = 160;
/// The characters of the snippet before the first term.
const SNIPPET_LEAD: usize = 40;

/// The terms of a search and the entries that it reads.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Query {
    terms: Vec<String>,
    /// Search the prompts.
    pub prompts: bool,
    /// Search the visible replies of the agent.
    pub replies: bool,
    /// Search the generated text of the user turn.
    pub generated: bool,
}

impl Query {
    /// A query for the words of `text`: the prompts and the replies, not
    /// the generated text. `None`: the text has no word.
    pub fn new(text: &str) -> Option<Query> {
        let terms: Vec<String> = text.split_whitespace().map(str::to_lowercase).collect();
        (!terms.is_empty()).then_some(Query {
            terms,
            prompts: true,
            replies: true,
            generated: false,
        })
    }

    /// The terms, in lower case.
    pub fn terms(&self) -> &[String] {
        &self.terms
    }

    /// True when the query reads `entry` and its text has each term.
    pub fn matches(&self, entry: &Entry) -> bool {
        let wanted = match entry.author {
            Author::Operator | Author::Unverified => self.prompts,
            Author::Agent => self.replies,
            Author::Generated => self.generated,
        };
        if !wanted {
            return false;
        }
        let text = entry.text.to_lowercase();
        self.terms.iter().all(|term| text.contains(term.as_str()))
    }

    /// One line of `text` around the first term in it.
    pub fn snippet(&self, text: &str) -> String {
        let at = self
            .terms
            .iter()
            .filter_map(|term| find_term(text, term))
            .min()
            .unwrap_or(0);
        // A term near the start: the snippet is the start of the text.
        let start = if text[..at].chars().count() <= SNIPPET_MAX / 2 {
            0
        } else {
            text[..at]
                .char_indices()
                .rev()
                .nth(SNIPPET_LEAD - 1)
                .map_or(0, |(i, _)| i)
        };
        let line = one_line(&text[start..], SNIPPET_MAX);
        if start > 0 {
            format!("…{line}")
        } else {
            line
        }
    }
}

/// The byte position of the first `term` (lower case) in `text`, without a
/// difference between upper case and lower case.
fn find_term(text: &str, term: &str) -> Option<usize> {
    text.char_indices().map(|(i, _)| i).find(|&i| {
        let mut rest = text[i..].chars().flat_map(char::to_lowercase);
        term.chars().all(|c| rest.next() == Some(c))
    })
}

/// One exchange with an entry that matches the query.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Match {
    /// The conversation.
    pub conversation: Conversation,
    /// The first entry of the exchange that matches.
    pub entry: Entry,
    /// One line of the entry around the first term.
    pub snippet: String,
    /// The prompt of the exchange. `None`: the match is the prompt, or the
    /// exchange has no prompt.
    pub prompt: Option<Entry>,
    /// The last reply of the exchange. `None`: the match is this reply, or
    /// the exchange has no reply.
    pub reply: Option<Entry>,
    /// The numbers of the first and of the last entry of the exchange.
    pub exchange: (usize, usize),
}

impl Reader {
    /// Gives each exchange with a match of `query` to `each`: the newest
    /// conversation first, and the exchanges of one conversation in the
    /// order of the time.
    pub fn search(
        &self,
        query: &Query,
        filter: &Filter,
        each: &mut dyn FnMut(Match) -> ControlFlow<()>,
    ) -> Scan {
        let mut problems: Vec<Problem> = Vec::new();
        let mut scan = self.scan(filter, &mut |conversation| {
            let loaded = match self.load(&conversation) {
                Ok(loaded) => loaded,
                Err(err) => {
                    problems.push(Problem {
                        provider: conversation.provider,
                        path: conversation.file.clone(),
                        reason: err.to_string(),
                    });
                    return ControlFlow::Continue(());
                }
            };
            for range in exchanges(&loaded.entries) {
                if let Some(found) = match_in(query, &conversation, &loaded.entries, range)
                    && each(found).is_break()
                {
                    return ControlFlow::Break(());
                }
            }
            ControlFlow::Continue(())
        });
        scan.problems.append(&mut problems);
        scan
    }
}

/// The match of `query` in the exchange `range` of `entries`.
fn match_in(
    query: &Query,
    conversation: &Conversation,
    entries: &[Entry],
    range: Range<usize>,
) -> Option<Match> {
    let exchange = &entries[range];
    let entry = exchange.iter().find(|entry| query.matches(entry))?;
    let other = |found: Option<&Entry>| found.filter(|e| e.index != entry.index).cloned();
    let prompt = exchange.first().filter(|first| first.author.is_prompt());
    let reply = exchange
        .iter()
        .rev()
        .find(|entry| entry.author == Author::Agent);
    Some(Match {
        conversation: conversation.clone(),
        snippet: query.snippet(&entry.text),
        prompt: other(prompt),
        reply: other(reply),
        exchange: (
            exchange.first().map_or(entry.index, |first| first.index),
            exchange.last().map_or(entry.index, |last| last.index),
        ),
        entry: entry.clone(),
    })
}

#[cfg(test)]
mod tests {
    use super::super::catalog::tests::{World, record};
    use super::*;
    use beadmux_testutil::history as fx;

    const ID: &str = "11111111-1111-4111-8111-111111111111";

    fn search(reader: &Reader, query: &Query, filter: &Filter) -> (Vec<Match>, Scan) {
        let mut found = Vec::new();
        let scan = reader.search(query, filter, &mut |m| {
            found.push(m);
            ControlFlow::Continue(())
        });
        (found, scan)
    }

    /// The epic fixture in the project root, a Codex rollout about the
    /// same topic, and conversations of two other projects.
    fn world() -> World {
        let w = World::new();
        let text = fx::fill(fx::CLAUDE_EPIC, &w.root, ID, "main");
        let file = fx::write_claude(w.claude_dir(), &w.root, ID, &text);
        fx::set_mtime(&file, 200);
        let text = fx::fill(fx::CODEX_CURRENT, &w.root, "codex-1", "main");
        let file = fx::write_codex(w.codex_dir(), "2026-11-05", "codex-1", &text);
        fx::set_mtime(&file, 300);
        let turns = [("user", "The epic coordination of the ZEBRA project")];
        w.claude(&w.base.join("src/my/app"), "other-1", 400, &turns);
        w.claude(&w.base.join("src/my-app-2"), "other-2", 400, &turns);
        w.codex(&w.base.join("src/other"), "other-3", 400, &turns);
        w
    }

    #[test]
    fn a_search_gives_the_exchange_of_each_match() {
        let w = world();
        let reader = w.reader(Vec::new());
        let query = Query::new("Epic  COORDINATION").unwrap();
        assert_eq!(query.terms(), ["epic", "coordination"]);
        let (found, scan) = search(&reader, &query, &Filter::default());
        assert!(scan.problems.is_empty() && !scan.stopped);
        let got: Vec<(String, usize)> = found
            .iter()
            .map(|m| (m.conversation.short_key(), m.entry.index))
            .collect();
        assert_eq!(
            got,
            [
                ("codex:codex-1".to_owned(), 2),
                ("claude:11111111".to_owned(), 1)
            ]
        );
        // The match is the prompt, so the match has the last reply.
        let first = &found[1];
        assert_eq!(first.entry.author, Author::Operator);
        assert_eq!(first.prompt, None);
        assert_eq!(first.exchange, (1, 6));
        assert_eq!(
            first.reply.as_ref().unwrap().text,
            "The epic coordination uses one coordinator session. It gives each child bead to \
             one helper session, so two agents do not edit the same file."
        );
        assert_eq!(
            first.snippet,
            "How must the epic coordination work when two agents edit the same file?"
        );
        // No text of another project.
        assert!(found.iter().all(|m| !format!("{m:?}").contains("ZEBRA")));
    }

    #[test]
    fn a_match_in_a_reply_has_its_prompt() {
        let w = world();
        let reader = w.reader(Vec::new());
        let query = Query::new("merge conflicts").unwrap();
        let (found, _) = search(&reader, &query, &Filter::default());
        assert_eq!(found.len(), 1);
        let m = &found[0];
        assert_eq!((m.entry.index, m.entry.author), (8, Author::Agent));
        assert_eq!(
            m.prompt.as_ref().unwrap().text,
            "Then why did the plan change to one worktree for each child?"
        );
        assert_eq!(m.reply, None);
        assert_eq!(m.exchange, (7, 9));
    }

    #[test]
    fn generated_text_and_hidden_text_do_not_match_by_default() {
        let w = world();
        let reader = w.reader(Vec::new());
        let none = |text: &str| {
            let (found, _) = search(&reader, &Query::new(text).unwrap(), &Filter::default());
            assert!(found.is_empty(), "{text}: {found:?}");
        };
        for hidden in [
            "HIDDEN-REASONING",
            "TOOL-PAYLOAD-OUTPUT",
            "PRIVATE-INSTRUCTIONS",
            "DEVELOPER-CONFIG",
            "SIDECHAIN-REPLY",
        ] {
            none(hidden);
        }
        none("COMPACT-SUMMARY");
        none("environment_context");
        let mut query = Query::new("COMPACT-SUMMARY").unwrap();
        query.generated = true;
        let (found, _) = search(&reader, &query, &Filter::default());
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].entry.author, Author::Generated);
        // The exchange of the summary starts at the prompt before it.
        assert_eq!(found[0].prompt.as_ref().unwrap().index, 7);
        // Hidden text never matches, also with the generated text.
        let mut query = Query::new("HIDDEN-REASONING").unwrap();
        query.generated = true;
        assert!(search(&reader, &query, &Filter::default()).0.is_empty());
    }

    #[test]
    fn a_query_can_read_only_the_prompts_or_only_the_replies() {
        let w = world();
        let reader = w.reader(Vec::new());
        let mut query = Query::new("worktree").unwrap();
        let indexes = |query: &Query| -> Vec<usize> {
            let filter = Filter {
                provider: Some(super::super::model::Provider::Claude),
                ..Filter::default()
            };
            search(&reader, query, &filter)
                .0
                .iter()
                .map(|m| m.entry.index)
                .collect()
        };
        // One match for each exchange: the prompt comes first.
        assert_eq!(indexes(&query), [7]);
        query.prompts = false;
        assert_eq!(indexes(&query), [8]);
        query.prompts = true;
        query.replies = false;
        assert_eq!(indexes(&query), [7]);
        assert_eq!(Query::new("  \n"), None);
    }

    #[test]
    fn the_filters_and_the_stop_apply_to_a_search() {
        let w = world();
        let reader = w.reader(vec![record("bdm-x-1", "x-1", &w.root, Some(ID))]);
        let query = Query::new("epic").unwrap();
        let bead = Filter {
            bead: Some("x-1".to_owned()),
            ..Filter::default()
        };
        let (found, _) = search(&reader, &query, &bead);
        assert!(found.len() >= 2);
        assert!(found.iter().all(|m| m.conversation.id == ID));
        // The first prompt of a bead session has no verified author.
        assert_eq!(found[0].entry.author, Author::Unverified);
        let mut count = 0;
        let scan = reader.search(&query, &Filter::default(), &mut |_| {
            count += 1;
            ControlFlow::Break(())
        });
        assert_eq!(count, 1);
        assert!(scan.stopped);
    }

    #[test]
    fn a_removed_file_is_a_problem_of_the_search() {
        let w = World::new();
        let file = w.claude(&w.root, "aaaa", 100, &[("user", "needle")]);
        w.claude(&w.root, "bbbb", 50, &[("user", "needle two")]);
        let reader = w.reader(Vec::new());
        let query = Query::new("needle").unwrap();
        let mut seen = Vec::new();
        let scan = reader.search(&query, &Filter::default(), &mut |m| {
            // The provider removes the next file during the search.
            if m.conversation.id == "aaaa" {
                std::fs::remove_file(reader.find("bbbb").unwrap().file).unwrap();
            }
            seen.push(m.conversation.id.clone());
            ControlFlow::Continue(())
        });
        assert_eq!(seen, ["aaaa"]);
        assert!(file.exists());
        assert_eq!(scan.problems.len(), 1, "{:?}", scan.problems);
        assert!(scan.problems[0].path.ends_with("bbbb.jsonl"));
    }

    #[test]
    fn a_snippet_is_one_line_around_the_first_term() {
        let query = Query::new("needle").unwrap();
        assert_eq!(query.snippet("A NEEDLE\nin the hay"), "A NEEDLE in the hay");
        let long = format!(
            "{} the Needle is here {}",
            "a ".repeat(60),
            "b ".repeat(200)
        );
        let snippet = query.snippet(&long);
        assert!(
            snippet.starts_with('…') && snippet.ends_with('…'),
            "{snippet}"
        );
        assert!(snippet.contains("the Needle is here"));
        assert!(snippet.chars().count() <= SNIPPET_MAX + 1);
        assert_eq!(find_term("İstanbul ÉTÉ", "été"), Some("İstanbul ".len()));
        assert_eq!(find_term("abc", "x"), None);
    }
}
