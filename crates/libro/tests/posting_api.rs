// Tests inspect the precise rejection and the resulting persisted state.
#![allow(clippy::unwrap_used)]
use libro::libro_core::{EconomicEvent, JournalEntry};
use libro::{EntryInput, LibroRepo, StorageError, parse_entry_input};
use serde_json::json;
use std::path::PathBuf;
use uuid::Uuid;

struct Workspace(PathBuf);
impl Workspace {
    fn new() -> Self {
        Self(std::env::temp_dir().join(format!("libro-api-{}", Uuid::now_v7())))
    }
}
impl Drop for Workspace {
    fn drop(&mut self) {
        std::fs::remove_dir_all(&self.0).unwrap();
    }
}

fn entry(repo: &LibroRepo, debit: &str, credit: &str) -> (EconomicEvent, JournalEntry) {
    let input:EntryInput=serde_json::from_value(json!({"date":"2001-01-02","description":"Posting","lines":[
        {"account":debit,"side":"debit","amount":"100"},{"account":credit,"side":"credit","amount":"100"}]})).unwrap();
    parse_entry_input(
        input,
        &repo.config().functional_currency,
        &repo.config().fiscal_calendar,
    )
    .unwrap()
}

fn rejected(err: &StorageError, rule: &str) {
    assert!(
        matches!(err,StorageError::Rejected(r) if r.diagnostics.iter().any(|d| d.rule_id==rule)),
        "{err}"
    );
}

#[test]
fn every_public_sealing_path_rejects_invalid_entries_without_publishing() {
    let dir = Workspace::new();
    let repo =
        libro::initialize(&dir.0, "Test".into(), "es-pgc-2026".into(), "EUR", vec![]).unwrap();
    let (ev, mut unbalanced) = entry(&repo, "572", "100");
    unbalanced.lines.pop();
    rejected(
        &repo.seal_batch(&[(ev, unbalanced)], None).unwrap_err(),
        "KERNEL-007",
    );
    let (ev, entry) = entry(&repo, "999999", "100");
    let batch = repo.save_draft("test", ev, entry).unwrap();
    rejected(&repo.seal_draft(&batch, None).unwrap_err(), "COA-001");
    rejected(&repo.seal_drafts(&[batch], None).unwrap_err(), "COA-001");
    rejected(&libro::approve(&repo, None, None).unwrap_err(), "COA-001");
    assert_eq!(repo.list_drafts().unwrap().len(), 1);
    assert_eq!(repo.list_journal("pgc-es", None).unwrap().len(), 0);
    assert!(repo.read_head("pgc-es").unwrap().is_none());
}

#[test]
fn later_book_rejection_is_checked_before_any_book_is_published() {
    let dir = Workspace::new();
    let repo = LibroRepo::init(
        &dir.0,
        "Test".into(),
        "EUR",
        vec![
            ("a".into(), "es-pgc-2026".into()),
            ("b".into(), "ifrs-core".into()),
        ],
    )
    .unwrap();
    let pair = entry(&repo, "570", "100");
    let err = repo.seal_batch(&[pair], None).unwrap_err();
    rejected(&err, "COA-001");
    for book in ["a", "b"] {
        assert!(repo.read_head(book).unwrap().is_none());
    }
}

#[test]
fn direct_reversal_and_forged_reversal_obey_the_official_book_policy() {
    let dir = Workspace::new();
    let mut repo =
        libro::initialize(&dir.0, "Test".into(), "es-pgc-2026".into(), "EUR", vec![]).unwrap();
    let (event, original) = entry(&repo, "572", "100");
    let seals = repo
        .seal_batch(&[(event.clone(), original.clone())], None)
        .unwrap();
    let date = original.posting_date;
    let mut forged = original.clone();
    forged.reverses = Some(seals[0].entry_hash.clone());
    rejected(
        &repo.seal_batch(&[(event, forged)], None).unwrap_err(),
        "REVERSAL-001",
    );
    repo.close_period("pgc-es", "2001-01").unwrap();
    rejected(
        &repo
            .reverse("pgc-es", 2001, 1, date, "Correction".into())
            .unwrap_err(),
        "PGC-006",
    );
    assert!(matches!(
        repo.reverse("pgc-es", 2000, 1, date, "Correction".into()),
        Err(StorageError::EntryNotFound {
            fiscal_year: 2000,
            ..
        })
    ));
    assert_eq!(repo.list_journal("pgc-es", None).unwrap().len(), 1);
}
