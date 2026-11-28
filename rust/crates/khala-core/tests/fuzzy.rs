//! Golden and property tests for `fuzzy` and `highlight`.

use khala_core::{fuzzy, highlight};
use proptest::prelude::*;
use std::fs;
use std::path::PathBuf;

fn golden(rel: &str) -> Vec<u8> {
    let p = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../goldens")
        .join(rel);
    fs::read(&p).unwrap_or_else(|e| panic!("{}: {e}", p.display()))
}

fn lines(rel: &str) -> Vec<Vec<u8>> {
    // Paths and queries are raw bytes (queries may be invalid UTF-8).
    golden(rel)
        .split(|&b| b == b'\n')
        .map(<[u8]>::to_vec)
        .collect()
}

fn corpus() -> Vec<Vec<u8>> {
    let mut v = lines("fuzzy/corpus.txt");
    assert_eq!(v.pop().as_deref(), Some(&b""[..]));
    v
}

fn queries() -> Vec<Vec<u8>> {
    // The first line is the empty query.
    let mut v = lines("fuzzy/queries.txt");
    assert_eq!(v.pop().as_deref(), Some(&b""[..]));
    v
}

fn lower(q: &[u8]) -> Vec<u8> {
    q.to_ascii_lowercase()
}

fn tsv(rel: &str) -> Vec<String> {
    String::from_utf8(golden(rel))
        .unwrap()
        .lines()
        .map(str::to_owned)
        .collect()
}

#[test]
fn match_sets_agree_with_goldens() {
    let corpus = corpus();
    let queries = queries();
    let mut checked = 0;
    for line in tsv("fuzzy/matches.tsv") {
        let mut it = line.split('\t');
        let qi: usize = it.next().unwrap().parse().unwrap();
        let count: usize = it.next().unwrap().parse().unwrap();
        let bits = it.next().unwrap().as_bytes();
        let q = lower(&queries[qi]);
        let mut got = 0;
        for (i, path) in corpus.iter().enumerate() {
            let nibble = (bits[i / 4] as char).to_digit(16).unwrap();
            let expected = (nibble >> (i % 4)) & 1 == 1;
            let actual = fuzzy::score(path, &q).is_some();
            assert_eq!(
                actual,
                expected,
                "query {:?} path {:?}",
                String::from_utf8_lossy(&queries[qi]),
                String::from_utf8_lossy(path)
            );
            got += usize::from(actual);
            checked += 1;
        }
        assert_eq!(got, count);
    }
    assert!(checked > 100_000);
}

#[test]
fn memchr_and_scalar_variants_agree() {
    let corpus = corpus();
    for q in queries() {
        let q = lower(&q);
        for p in &corpus {
            let a = fuzzy::score_with::<false, true>(p, &q);
            let b = fuzzy::score_with::<false, false>(p, &q);
            assert_eq!(a, b);
        }
    }
}

#[test]
fn empty_query_matches_everything() {
    assert!(fuzzy::score(b"", b"").is_some());
    assert!(fuzzy::score(b"/a/b", b"").is_some());
    assert!(fuzzy::score(b"", b"a").is_none());
}

#[test]
fn filename_matches_rank_above_directory_matches() {
    let in_name = fuzzy::score(b"/home/u/docs/notes.txt", b"notes").unwrap();
    let in_dir = fuzzy::score(b"/home/u/notes/todo.txt", b"notes").unwrap();
    assert!(in_name > in_dir);
}

#[test]
fn windows_backslash_is_a_separator() {
    let p = br"C:\Users\me\notes.txt";
    // With backslash separators the query is a filename prefix; without, the
    // whole path is the "filename" and the match is not.
    let win = fuzzy::score_with::<true, true>(p, b"notes").unwrap();
    let unix = fuzzy::score_with::<false, true>(p, b"notes").unwrap();
    assert!(win > unix + 20.0, "win {win} unix {unix}");
    // The match decision doesn't depend on the platform.
    assert_eq!(
        fuzzy::score_with::<true, true>(p, b"zzz").is_some(),
        fuzzy::score_with::<false, true>(p, b"zzz").is_some()
    );
}

#[test]
fn case_insensitive_ascii_only() {
    assert!(fuzzy::score(b"/Foo/BAR.txt", b"fbar").is_some());
    // Non-ASCII bytes compare exactly, like the C++.
    assert!(fuzzy::score("/É".as_bytes(), "é".as_bytes()).is_none());
    assert!(fuzzy::score("/é".as_bytes(), "é".as_bytes()).is_some());
}

fn is_subsequence_ci(path: &[u8], q: &[u8]) -> bool {
    let mut it = path.iter().map(u8::to_ascii_lowercase);
    q.iter().all(|c| it.any(|p| p == *c))
}

proptest! {
    // Small alphabet so that matches are common.
    #[test]
    fn matches_iff_subsequence(path in "[a-cA-C/_.]{0,24}", q in "[a-c]{0,6}") {
        let q = fuzzy::lowercase_query(&q);
        prop_assert_eq!(
            fuzzy::score(path.as_bytes(), &q).is_some(),
            is_subsequence_ci(path.as_bytes(), &q)
        );
    }

    #[test]
    fn monotonic_under_extension(path in "[a-cA-C/_.]{0,24}", q in "[a-c]{1,6}") {
        let q = fuzzy::lowercase_query(&q);
        if fuzzy::score(path.as_bytes(), &q).is_some() {
            for n in 0..q.len() {
                prop_assert!(fuzzy::score(path.as_bytes(), &q[..n]).is_some());
            }
        }
    }

    #[test]
    fn positions_are_a_valid_alignment(path in "[a-cA-C/_.]{0,24}", q in "[a-c]{1,6}") {
        let q = fuzzy::lowercase_query(&q);
        let pos = highlight::match_positions(path.as_bytes(), &q);
        if fuzzy::score(path.as_bytes(), &q).is_some() {
            prop_assert_eq!(pos.len(), q.len());
            prop_assert!(pos.windows(2).all(|w| w[0] < w[1]));
            for (p, c) in pos.iter().zip(&q) {
                prop_assert_eq!(path.as_bytes()[*p].to_ascii_lowercase(), *c);
            }
        } else {
            prop_assert!(pos.is_empty());
        }
    }
}

#[test]
fn highlight_positions_agree_with_goldens() {
    let corpus = corpus();
    let queries = queries();
    let mut n = 0;
    for line in tsv("highlight/positions.tsv") {
        let mut it = line.split('\t');
        let qi: usize = it.next().unwrap().parse().unwrap();
        let pi: usize = it.next().unwrap().parse().unwrap();
        let expected: Vec<usize> = it
            .next()
            .unwrap_or("")
            .split(',')
            .filter(|s| !s.is_empty())
            .map(|s| s.parse().unwrap())
            .collect();
        let q = lower(&queries[qi]);
        let got = highlight::match_positions(&corpus[pi], &q);
        assert_eq!(got, expected, "query {qi} path {pi}");
        n += 1;
    }
    assert!(n > 1000);
}

#[test]
fn highlight_edge_cases() {
    assert!(highlight::match_positions(b"abc", b"").is_empty());
    assert!(highlight::match_positions(b"abc", b"d").is_empty());
    assert!(highlight::match_positions(b"", b"a").is_empty());
    assert_eq!(highlight::match_positions(b"/x/FooBar", b"fb"), vec![3, 6]);
}
