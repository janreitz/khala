// Differential and regression tests for the fuzzy scorers.
//
// fuzzy_score_5 (scalar) is the reference implementation; fuzzy_score_5_simd
// must agree with it on every input. Run via `ctest` or directly.

#include "fuzzy.h"
#include "utility.h"

#include <cstdio>
#include <cstdlib>
#include <optional>
#include <random>
#include <string>
#include <string_view>
#include <vector>

namespace
{

int failures = 0;
int checks = 0;

std::string describe(const std::optional<float> &score)
{
    return score ? std::to_string(*score) : std::string("no match");
}

// Independent reference for the match predicate: is `query_lower` a
// case-insensitive subsequence of `path`?
bool is_subsequence(std::string_view path, std::string_view query_lower)
{
    size_t q = 0;
    for (size_t i = 0; i < path.size() && q < query_lower.size(); ++i) {
        const auto c = static_cast<unsigned char>(path[i]);
        const auto lower =
            static_cast<char>((c >= 'A' && c <= 'Z') ? c + 0x20 : c);
        if (lower == query_lower[q]) {
            ++q;
        }
    }
    return q == query_lower.size();
}

void expect_scores_match(std::string_view path, std::string_view query_lower,
                         const char *context)
{
    ++checks;
    const auto scalar = fuzzy::fuzzy_score_5(path, query_lower);
    const auto simd = fuzzy::fuzzy_score_5_simd(path, query_lower);

    // Both implementations perform the same additions in the same order, so
    // they should agree bit-for-bit rather than just approximately -- and on
    // whether there is a match at all.
    if (scalar != simd) {
        ++failures;
        std::printf("FAIL [%s]\n  path  : %.*s\n  query : %.*s\n"
                    "  scalar: %s\n  simd  : %s\n",
                    context, static_cast<int>(path.size()), path.data(),
                    static_cast<int>(query_lower.size()), query_lower.data(),
                    describe(scalar).c_str(), describe(simd).c_str());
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

        expect(fuzzy::fuzzy_score_5_simd(deep, "target").has_value(),
               "long path still matches");
    }
}

// Documents current behaviour rather than endorsing it: the length penalty has
// no upper bound, so a perfect filename match on a very long path gets a
// negative score. Since matching no longer depends on the score, such paths
// are still found -- they just rank low. fuzzy_score_2 clamps the same penalty
// at 100 characters; the later variants dropped that clamp. Update this test
// if the penalty is bounded.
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

    expect(score_at(4096).has_value(), "4096-char path matches");
    expect(*score_at(4096) < 0.0F,
           "4096-char path has a negative score (unbounded penalty)");
    expect(*score_at(100) > *score_at(3000), "length penalty is monotonic");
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
        const auto score =
            fuzzy::fuzzy_score_5_simd(pair.path, pair.should_not_match);
        if (score) {
            ++failures;
            std::printf("FAIL [case fold aliasing]\n  '%s' must not match "
                        "'%s' (score %f)\n",
                        pair.path, pair.should_not_match,
                        static_cast<double>(*score));
        }
    }
}

void test_case_insensitivity()
{
    const char *path = "/home/jan/Documents/CamelCaseFileName.txt";
    expect(fuzzy::fuzzy_score_5_simd(path, "camelcase").has_value(),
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

// The contract incremental refinement relies on: a path matches exactly when
// the query is a case-insensitive subsequence of it -- independent of score.
void test_match_iff_subsequence()
{
    std::mt19937 rng(0xBEEF);
    const std::string alphabet = "abcdefghijklmnopqrstuvwxyz./_-0123456789";

    const auto check = [](std::string_view path, std::string_view query) {
        ++checks;
        const bool expected = is_subsequence(path, query);
        const bool got = fuzzy::fuzzy_score_5_simd(path, query).has_value();
        if (expected != got) {
            ++failures;
            std::printf("FAIL [match iff subsequence]\n  path  : %.*s\n"
                        "  query : %.*s\n  expected %s, got %s\n",
                        static_cast<int>(path.size()), path.data(),
                        static_cast<int>(query.size()), query.data(),
                        expected ? "match" : "no match",
                        got ? "match" : "no match");
        }
    };

    for (const auto &path : corpus()) {
        for (const auto &query : queries()) {
            check(path, query);
        }
        // Random queries: mostly non-subsequences, exercising the no-match path
        for (int trial = 0; trial < 300; ++trial) {
            std::string query;
            const size_t len = 1 + (rng() % 6);
            for (size_t i = 0; i < len; ++i) {
                query += alphabet[rng() % alphabet.size()];
            }
            check(path, query);
        }
    }

    // Gap penalties used to push real matches below the internal -1000
    // "impossible" sentinel, which then reported them as non-matches.
    std::string far_apart = "/a";
    while (far_apart.size() < 3000) {
        far_apart += "/xxxxxxxx";
    }
    far_apart += "/b.txt";
    check(far_apart, "ab");
    const auto far_score = fuzzy::fuzzy_score_5_simd(far_apart, "ab");
    expect(far_score.has_value() && *far_score < -999.0F,
           "far-apart match scores below the old sentinel yet still matches");
}

// Extending a query can only shrink the set of matches.
void test_match_is_monotonic_under_extension()
{
    std::mt19937 rng(0xF00D);
    const std::string alphabet = "abcdefghijklmnopqrstuvwxyz./_";

    for (const auto &path : corpus()) {
        for (int trial = 0; trial < 300; ++trial) {
            std::string query;
            const size_t len = 1 + (rng() % 5);
            for (size_t i = 0; i < len; ++i) {
                query += alphabet[rng() % alphabet.size()];
            }
            const auto extended = query + alphabet[rng() % alphabet.size()];
            ++checks;
            if (fuzzy::fuzzy_score_5_simd(path, extended) &&
                !fuzzy::fuzzy_score_5_simd(path, query)) {
                ++failures;
                std::printf("FAIL [monotonic] '%s' matches '%s' but not '%s'\n",
                            path.c_str(), extended.c_str(), query.c_str());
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
    test_match_iff_subsequence();
    test_match_is_monotonic_under_extension();
    test_long_paths();
    test_length_penalty_is_unbounded();
    test_no_case_fold_aliasing();
    test_case_insensitivity();
    test_random_subsequences();

    std::printf("\n%d checks, %d failure(s)\n", checks, failures);
    return failures == 0 ? EXIT_SUCCESS : EXIT_FAILURE;
}
