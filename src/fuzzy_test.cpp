// Differential and regression tests for the fuzzy scorers.
//
// fuzzy_score_5 (scalar) is the reference implementation; fuzzy_score_5_simd
// must agree with it on every input. Run via `ctest` or directly.

#include "fuzzy.h"
#include "utility.h"

#include <cstdio>
#include <cstdlib>
#include <random>
#include <string>
#include <string_view>
#include <vector>

namespace
{

int failures = 0;
int checks = 0;

void expect_scores_match(std::string_view path, std::string_view query_lower,
                         const char *context)
{
    ++checks;
    const float scalar = fuzzy::fuzzy_score_5(path, query_lower);
    const float simd = fuzzy::fuzzy_score_5_simd(path, query_lower);

    // Both implementations perform the same additions in the same order, so
    // they should agree bit-for-bit rather than just approximately.
    if (scalar != simd) {
        ++failures;
        std::printf("FAIL [%s]\n  path  : %.*s\n  query : %.*s\n"
                    "  scalar: %f\n  simd  : %f\n",
                    context, static_cast<int>(path.size()), path.data(),
                    static_cast<int>(query_lower.size()), query_lower.data(),
                    static_cast<double>(scalar), static_cast<double>(simd));
    }
}

void expect(bool condition, const char *what)
{
    ++checks;
    if (!condition) {
        ++failures;
        std::printf("FAIL [%s]\n", what);
    }
}

const std::vector<std::string> &corpus()
{
    static const std::vector<std::string> paths = {
        "/home/jan/projects/khala/src/fuzzy.cpp",
        "/home/jan/projects/khala/src/window_wayland.cpp",
        "/home/jan/projects/khala/README.md",
        "/home/jan/.config/khala/config.ini",
        "/usr/share/applications/firefox.desktop",
        "/home/jan/Documents/CamelCaseFileName.txt",
        "/home/jan/Documents/snake_case_file.txt",
        "/home/jan/Documents/kebab-case-file.txt",
        "/home/jan/Documents/dotted.name.tar.gz",
        "/home/jan/Documents/file with spaces.pdf",
        "relative/path/no/leading/slash.txt",
        "noslashatall.txt",
        "/",
        "/a",
        "",
        // Characters that a naive `| 0x20` case fold would alias onto each
        // other: '~'/'^', '{'/'[', '}'/']', '|'/'\\', '-'/'\r'.
        "/home/jan/backups/notes.txt~",
        "/home/jan/backups/notes.txt^",
        "/home/jan/archive/[2024]/report.pdf",
        "/home/jan/archive/{2024}/report.pdf",
        "/home/jan/archive/a|b",
        "/home/jan/archive/a\\b",
        // Non-ASCII, to make sure byte-wise scanning stays consistent.
        "/home/jan/Dokumente/Übersicht.txt",
        "/home/jan/Documents/naïve-café.md",
    };
    return paths;
}

const std::vector<std::string> &queries()
{
    static const std::vector<std::string> qs = {
        "",      "f",   "fu",     "fuzzy",  "fuzzycpp", "src",  "khala",
        "cfg",   "ini", "txt",    "readme", "wayland",  "ccfn", "snake",
        "kebab", "tar", "spaces", "slash",  "~",        "^",    "[",
        "{",     "|",   "\\",     "-",      "2024",     "a",    "z",
        "/",     ".",   "zzzzz",  "aaaaaa", "notes",    "abc",
    };
    return qs;
}

void test_simd_matches_scalar()
{
    for (const auto &path : corpus()) {
        for (const auto &query : queries()) {
            expect_scores_match(path, query, "corpus");
        }
    }
}

// The scorer previously lowercased into a fixed 512-byte stack buffer, so any
// path longer than that corrupted the stack. Exercise well past that bound.
void test_long_paths()
{
    for (const size_t target_len :
         {100U, 511U, 512U, 513U, 1024U, 4096U, 8192U}) {
        std::string deep = "/home/jan";
        while (deep.size() < target_len) {
            deep += "/some_reasonably_long_directory_name";
        }
        deep += "/target.txt";

        expect_scores_match(deep, "target", "long path");
        expect_scores_match(deep, "targettxt", "long path");
        expect_scores_match(deep, "some", "long path");

        // Note: paths longer than ~3800 characters currently score negative
        // even on a perfect filename match, because the length penalty
        // (path_len * 0.02) is unbounded -- see test_length_penalty_is_
        // unbounded below. Only assert matching below that cliff.
        if (deep.size() < 2000) {
            expect(fuzzy::fuzzy_score_5_simd(deep, "target") > 0.0F,
                   "long path still matches");
        }
    }
}

// Documents current behaviour rather than endorsing it: the length penalty has
// no upper bound, so a perfect filename match on a very long path scores below
// the `score > 0` threshold the ranker filters on and becomes unfindable.
// fuzzy_score_2 clamps the same penalty at 100 characters; the later variants
// dropped that clamp. Update this test if the penalty is bounded.
void test_length_penalty_is_unbounded()
{
    const auto score_at = [](size_t target_len) {
        std::string deep = "/home/jan";
        while (deep.size() < target_len) {
            deep += "/some_reasonably_long_directory_name";
        }
        deep += "/target.txt";
        return fuzzy::fuzzy_score_5_simd(deep, "target");
    };

    expect(score_at(100) > 0.0F, "short path matches");
    expect(score_at(3000) > 0.0F, "3000-char path still matches");
    expect(score_at(4096) < 0.0F,
           "4096-char path is penalised below the ranker's cutoff");
    expect(score_at(100) > score_at(3000), "length penalty is monotonic");
}

// Case folding must not alias distinct printable characters onto each other.
void test_no_case_fold_aliasing()
{
    struct Pair {
        const char *path;
        const char *should_not_match;
    };
    const Pair pairs[] = {
        {"/home/jan/notes.txt^", "~"},   {"/home/jan/notes.txt~", "^"},
        {"/home/jan/[2024]/r.pdf", "{"}, {"/home/jan/{2024}/r.pdf", "["},
        {"/home/jan/a\\b", "|"},         {"/home/jan/a|b", "\\"},
    };

    for (const auto &pair : pairs) {
        ++checks;
        const float score =
            fuzzy::fuzzy_score_5_simd(pair.path, pair.should_not_match);
        if (score > 0.0F) {
            ++failures;
            std::printf("FAIL [case fold aliasing]\n  '%s' must not match "
                        "'%s' (score %f)\n",
                        pair.path, pair.should_not_match,
                        static_cast<double>(score));
        }
    }
}

void test_case_insensitivity()
{
    const char *path = "/home/jan/Documents/CamelCaseFileName.txt";
    expect(fuzzy::fuzzy_score_5_simd(path, "camelcase") > 0.0F,
           "lowercase query matches mixed-case path");
    expect(fuzzy::fuzzy_score_5_simd(path, "camelcase") ==
               fuzzy::fuzzy_score_5(path, "camelcase"),
           "mixed-case path scores identically in both implementations");
}

// Randomised subsequences drawn from the corpus, so matches are common rather
// than the overwhelmingly-no-match case the fixed query list produces.
void test_random_subsequences()
{
    std::mt19937 rng(0xC0FFEE);

    for (const auto &path : corpus()) {
        if (path.empty()) {
            continue;
        }
        std::uniform_int_distribution<size_t> pos(0, path.size() - 1);

        for (int trial = 0; trial < 200; ++trial) {
            const size_t query_len = 1 + (rng() % 8);
            std::string query;
            size_t cursor = pos(rng);
            while (query.size() < query_len && cursor < path.size()) {
                const auto c = static_cast<unsigned char>(path[cursor]);
                query +=
                    static_cast<char>((c >= 'A' && c <= 'Z') ? c + 0x20 : c);
                cursor += 1 + (rng() % 3);
            }
            if (!query.empty()) {
                expect_scores_match(path, query, "random subsequence");
            }
        }
    }
}

// The SIMD helpers switch between 16-byte blocks and a scalar remainder, so
// check every length and every match position across several block boundaries
// against a plain scalar scan. Strings are unpadded heap allocations, so ASan
// flags any read outside [data, data + len).
void test_find_last_or_boundaries()
{
    for (size_t len = 0; len <= 70; ++len) {
        for (size_t pos = 0; pos <= len; ++pos) { // pos == len: no match
            std::string s(len, 'x');
            if (pos < len) {
                s[pos] = '/';
            }
            const std::string heap_copy = s; // exact-size, unpadded
            const int expected = pos < len ? static_cast<int>(pos) : -1;
            ++checks;
            const int got = simd_find_last_or(heap_copy, '/', -1);
            if (got != expected) {
                ++failures;
                std::printf("FAIL [simd_find_last_or] len=%zu pos=%zu "
                            "expected=%d got=%d\n",
                            len, pos, expected, got);
            }
        }
    }
    // Multiple matches: must return the last one, including when the last
    // match sits in the scalar head and an earlier one does not exist.
    const std::string multi = "/a/b/c/d/e/f/g/h/i/j/k/l/m/n";
    expect(simd_find_last_or(multi, '/', -1) ==
               static_cast<int>(multi.rfind('/')),
           "simd_find_last_or returns the last of several matches");
}

void test_find_first_or_ci_boundaries()
{
    for (size_t len = 0; len <= 70; ++len) {
        for (size_t pos = 0; pos <= len; ++pos) {
            for (const char placed : {'q', 'Q'}) {
                std::string s(len, 'x');
                if (pos < len) {
                    s[pos] = placed;
                }
                for (size_t start = 0; start <= len; ++start) {
                    const int expected = (pos < len && pos >= start)
                                             ? static_cast<int>(pos)
                                             : -1;
                    ++checks;
                    const int got = simd_find_first_or_ci(s.data(), s.size(),
                                                          'q', start, -1);
                    if (got != expected) {
                        ++failures;
                        std::printf("FAIL [simd_find_first_or_ci] len=%zu "
                                    "pos=%zu start=%zu placed=%c "
                                    "expected=%d got=%d\n",
                                    len, pos, start, placed, expected, got);
                    }
                }
            }
        }
    }
}

} // namespace

int main()
{
    test_find_last_or_boundaries();
    test_find_first_or_ci_boundaries();
    test_simd_matches_scalar();
    test_long_paths();
    test_length_penalty_is_unbounded();
    test_no_case_fold_aliasing();
    test_case_insensitivity();
    test_random_subsequences();

    std::printf("\n%d checks, %d failure(s)\n", checks, failures);
    return failures == 0 ? EXIT_SUCCESS : EXIT_FAILURE;
}
