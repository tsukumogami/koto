use std::time::Duration;

use super::*;
use crate::session::needed::MAX_LINE_BYTES;

fn line(answer: Option<Answer>) -> String {
    match answer {
        Some(a @ Answer::Undecided(_)) => a.line(),
        other => panic!("{other:?}"),
    }
}

#[test]
fn nothing_unchecked_answers_nothing() {
    assert_eq!(Unchecked::default().answer(3, None), None);
}

#[test]
fn the_line_counts_the_unchecked_and_names_the_first() {
    let mut unchecked = Unchecked::default();
    unchecked.add("a", "it failed".to_string());
    unchecked.add("b", "it failed too".to_string());
    assert_eq!(
        line(unchecked.answer(5, None)),
        "can't decide: 2 of 5 sessions' bucket copies weren't checked; session a: it failed"
    );
}

#[test]
fn a_long_name_and_reason_never_push_out_the_count_or_the_limit() {
    let mut unchecked = Unchecked::default();
    unchecked.add(&"n".repeat(300), "r".repeat(300));
    let limit = Limit::from_now(Duration::from_millis(3500));
    let line = line(unchecked.answer(316, Some(limit)));
    assert!(line.len() <= MAX_LINE_BYTES);
    assert!(
        line.starts_with(
            "can't decide: 1 of 316 sessions' bucket copies weren't checked (the 3500 ms limit \
             was reached); session nnn"
        ),
        "{line}"
    );
    assert!(line.contains("...: rrr"), "{line}");
}

#[test]
fn a_reason_with_line_breaks_stays_on_one_line() {
    let mut unchecked = Unchecked::default();
    unchecked.add("a", "answered 503:\n<Error>\r\n\tSlowDown\n\n".to_string());
    assert_eq!(
        line(unchecked.answer(1, None)),
        "can't decide: 1 of 1 sessions' bucket copies weren't checked; session a: answered 503: \
         <Error> SlowDown"
    );
}
