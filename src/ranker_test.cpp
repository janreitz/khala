// Tests for StreamingRanker's incremental refinement. Every result is checked
// against a brute-force scan of the whole index. Run via `ctest` or directly.

#include "fuzzy.h"
#include "indexer.h"
#include "lastwriterwinsslot.h"
#include "packed_strings.h"
#include "ranker.h"
#include "streamingindex.h"

#include <algorithm>
#include <chrono>
#include <cstdio>
#include <cstdlib>
#include <functional>
#include <random>
#include <set>
#include <string>
#include <thread>
#include <vector>

namespace
{

int failures = 0;
int checks = 0;

void expect(bool condition, const std::string &what)
{
    ++checks;
    if (!condition) {
        ++failures;
        std::printf("FAIL [%s]\n", what.c_str());
    }
}

std::vector<std::string> make_corpus(size_t count, unsigned seed)
{
    static const std::vector<std::string> segments = {
        "home",  "jan",       "projects", "khala",  "src",      "util",
        "main",  "include",   "build",    "docs",   "Readme",   "CMake",
        "lib",   "test_data", "assets",   "fonts",  "Makefile", "config",
        "notes", "archive",   "2024",     "photos", "my-app",   "SrcUtil",
        "a",     "zz",        "backup~",  "[old]",  "x.y.z",    "LICENSE"};
    static const std::vector<std::string> extensions = {
        "", ".cpp", ".h", ".txt", ".md", ".json", ".tar.gz", ".ini"};

    // Unique, like a real index: duplicates would make "no duplicate results"
    // ambiguous.
    std::mt19937 rng(seed);
    std::set<std::string> seen;
    std::vector<std::string> paths;
    paths.reserve(count);
    while (paths.size() < count) {
        std::string path;
        const size_t depth = 2 + (rng() % 6);
        for (size_t d = 0; d < depth; ++d) {
            path += "/" + segments[rng() % segments.size()];
        }
        path += extensions[rng() % extensions.size()];
        if (seen.insert(path).second) {
            paths.push_back(std::move(path));
        }
    }
    return paths;
}

// Adds `paths` to `index` in chunks of varying size (all <= MAX_CHUNK_SIZE).
void add_chunks(StreamingIndex &index, const std::vector<std::string> &paths,
                size_t first, size_t last, unsigned seed)
{
    std::mt19937 rng(seed);
    size_t i = first;
    while (i < last) {
        const size_t size =
            std::min(last - i, 1 + (rng() % indexer::MAX_CHUNK_SIZE));
        PackedStrings chunk;
        for (size_t j = i; j < i + size; ++j) {
            chunk.push(paths[j]);
        }
        index.add_chunk(std::move(chunk));
        i += size;
    }
}

struct Reference {
    size_t match_count = 0;
    std::vector<float> top_scores; // descending
};

Reference brute_force(const std::vector<std::string> &paths,
                      const std::string &query, size_t n)
{
    Reference ref;
    if (query.empty()) {
        return ref; // the empty query shows no results
    }
    std::vector<float> scores;
    for (const auto &path : paths) {
        if (const auto score = fuzzy::fuzzy_score_5_simd(path, query)) {
            scores.push_back(*score);
        }
    }
    ref.match_count = scores.size();
    std::sort(scores.begin(), scores.end(), std::greater<>{});
    scores.resize(std::min(n, scores.size()));
    ref.top_scores = std::move(scores);
    return ref;
}

class Driver
{
  public:
    explicit Driver(StreamingIndex &index)
        // Leaked deliberately: if the ranker hangs, its destructor would
        // block on join() and the test would never report.
        : ranker_(new StreamingRanker(index, slot_))
    {
    }

    // Requests `query` and waits for an update satisfying `done`.
    ResultUpdate
    request(const std::string &query, size_t n,
            const std::function<bool(const ResultUpdate &)> &done = {})
    {
        ResultUpdate update;
        while (slot_.try_read(update)) {
        }
        ranker_->update_request(query, n);
        return wait_for(query, done);
    }

    ResultUpdate
    wait_for(const std::string &query,
             const std::function<bool(const ResultUpdate &)> &done = {})
    {
        const auto deadline =
            std::chrono::steady_clock::now() + std::chrono::seconds(10);
        while (std::chrono::steady_clock::now() < deadline) {
            ResultUpdate update;
            if (slot_.try_read(update) && update.query == query &&
                (done ? done(update) : update.scan_complete)) {
                return update;
            }
            std::this_thread::sleep_for(std::chrono::microseconds(200));
        }
        std::printf("FAIL [no result for '%s' within 10s]\n", query.c_str());
        std::fflush(stdout);
        std::_Exit(EXIT_FAILURE);
    }

  private:
    LastWriterWinsSlot<ResultUpdate> slot_;
    StreamingRanker *ranker_;
};

void expect_matches_reference(const ResultUpdate &update,
                              const std::vector<std::string> &paths,
                              const std::string &query, size_t n,
                              const std::string &context)
{
    const auto ref = brute_force(paths, query, n);
    const std::string where =
        context + " '" + query + "' n=" + std::to_string(n);

    expect(update.total_available_results == ref.match_count,
           where + ": match count " +
               std::to_string(update.total_available_results) + ", expected " +
               std::to_string(ref.match_count));

    std::vector<float> scores;
    std::set<std::string> seen;
    bool pairing_ok = true;
    for (const auto &result : update.results) {
        scores.push_back(result.score);
        seen.insert(result.path);
        // Catches stale or out-of-range indices: the path must really have
        // the score reported for it.
        const auto rescored = fuzzy::fuzzy_score_5_simd(result.path, query);
        pairing_ok = pairing_ok && rescored && *rescored == result.score;
    }
    expect(pairing_ok, where + ": every result's score matches its path");
    expect(seen.size() == update.results.size(),
           where + ": no duplicate results");
    expect(std::is_sorted(scores.begin(), scores.end(), std::greater<>{}),
           where + ": results sorted by descending score");
    expect(scores == ref.top_scores,
           where + ": top scores equal a full scan's (" +
               std::to_string(scores.size()) + " vs " +
               std::to_string(ref.top_scores.size()) + ")");
}

void test_typing_sessions()
{
    const auto paths = make_corpus(20000, 1);
    StreamingIndex index;
    add_chunks(index, paths, 0, paths.size(), 11);
    index.mark_scan_complete();

    Driver driver(index);
    const std::vector<std::vector<std::string>> sessions = {
        // Typing, backspacing, then diverging from a shared prefix
        {"s", "sr", "src", "src/", "src/u", "src/ut", "src/uti", "src/util",
         "src/uti", "src/ut", "src/u", "src/m", "src/ma", "src/mai"},
        // Pasting whole queries, and the empty query in between
        {"", "cmake", "cmakelists", "", "readme.md"},
        // Divergent edit, then extension of the new branch
        {"k", "kh", "kha", "khala", "kh", "kx", "kxz"},
        // A query with no matches, refined further, then backspaced
        {"zzzzq", "zzzzqa", "zzzzq", "zzzz", "zz"},
        // Punctuation that would alias under a naive case fold
        {"~", "[", "[o", "{"},
    };
    for (const auto &session : sessions) {
        for (const auto &query : session) {
            const auto update = driver.request(query, 40);
            expect_matches_reference(update, paths, query, 40, "typing");
        }
    }
}

// Refinement covers only the chunks its base had seen; chunks indexed later
// must still be scanned in full, including after backspacing to an entry that
// was created before they arrived.
void test_refinement_while_indexing()
{
    const auto paths = make_corpus(20000, 2);
    const size_t half = paths.size() / 2;
    StreamingIndex index;
    add_chunks(index, paths, 0, half, 21);
    const size_t first_half_chunks = index.get_available_chunks();

    Driver driver(index);
    const auto at_first_half = [&](const ResultUpdate &u) {
        return u.processed_chunks == first_half_chunks;
    };
    driver.request("s", 40, at_first_half);
    driver.request("sr", 40, at_first_half); // refined over the first half

    add_chunks(index, paths, half, paths.size(), 22);
    index.mark_scan_complete();

    const auto sr = driver.wait_for("sr");
    expect_matches_reference(sr, paths, "sr", 40, "while indexing");

    // "s" was cached before the second half existed
    const auto s = driver.request("s", 40);
    expect_matches_reference(s, paths, "s", 40, "backspace after indexing");

    const auto src = driver.request("src", 40);
    expect_matches_reference(src, paths, "src", 40, "extend after indexing");
}

// Scrolling past the top-results heap rebuilds it from the stored matches.
void test_scroll_past_heap()
{
    const auto paths = make_corpus(20000, 3);
    StreamingIndex index;
    add_chunks(index, paths, 0, paths.size(), 31);
    index.mark_scan_complete();

    Driver driver(index);
    for (const size_t n : {40U, 1024U, 1025U, 3000U, 3001U, 40U}) {
        const auto update = driver.request("a", n);
        expect_matches_reference(update, paths, "a", n, "scroll");
    }
    // A refinement created after scrolling honours the larger count too
    const auto update = driver.request("am", 3001);
    expect_matches_reference(update, paths, "am", 3001, "scroll then refine");
}

// Cached matches are chunk indices. After the index is cleared and rebuilt,
// they refer to different chunks -- extending a cached query must not reuse
// them. Under ASan, stale reuse shows up as out-of-bounds reads.
void test_index_reload_while_idle()
{
    const auto before = make_corpus(20000, 4);
    StreamingIndex index;
    add_chunks(index, before, 0, before.size(), 41);
    index.mark_scan_complete();

    Driver driver(index);
    driver.request("s", 40);
    driver.request("sr", 40);

    // Fewer, smaller chunks, so stale local indices would be out of range
    const auto after = make_corpus(3000, 5);
    index.clear();
    add_chunks(index, after, 0, after.size(), 42);
    index.mark_scan_complete();

    const auto src = driver.request("src", 40);
    expect_matches_reference(src, after, "src", 40, "extend after reload");
    const auto s = driver.request("s", 40);
    expect_matches_reference(s, after, "s", 40, "backspace after reload");
}

// A reload while the ranker waits for more chunks must wake it up rather
// than leave it waiting for the old chunk count.
void test_index_reload_mid_scan()
{
    const auto before = make_corpus(20000, 6);
    StreamingIndex index;
    add_chunks(index, before, 0, before.size(), 61);
    const size_t chunks_before = index.get_available_chunks();

    Driver driver(index);
    driver.request("s", 40, [&](const ResultUpdate &u) {
        return u.processed_chunks == chunks_before;
    });

    const auto after = make_corpus(2000, 7);
    index.clear();
    add_chunks(index, after, 0, after.size(), 62);
    index.mark_scan_complete();

    const auto s = driver.wait_for("s");
    expect_matches_reference(s, after, "s", 40, "reload mid scan");
}

} // namespace

int main()
{
    test_typing_sessions();
    test_refinement_while_indexing();
    test_scroll_past_heap();
    test_index_reload_while_idle();
    test_index_reload_mid_scan();

    std::printf("\n%d checks, %d failure(s)\n", checks, failures);
    return failures == 0 ? EXIT_SUCCESS : EXIT_FAILURE;
}
