// Tests for the streaming indexer's chunking and its interaction with the
// ranker. Creates a temporary directory tree; run via `ctest` or directly.

#include "indexer.h"
#include "lastwriterwinsslot.h"
#include "ranker.h"
#include "streamingindex.h"

#include <algorithm>
#include <chrono>
#include <cstdio>
#include <cstdlib>
#include <filesystem>
#include <fstream>
#include <optional>
#include <random>
#include <set>
#include <string>
#include <thread>
#include <vector>

namespace fs = std::filesystem;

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

struct TempDir {
    fs::path path;

    explicit TempDir(const std::string &name)
        : path(fs::temp_directory_path() / ("khala_indexer_test_" + name + "_" +
                                            std::to_string(std::random_device{}())))
    {
        fs::remove_all(path);
        fs::create_directories(path);
    }
    ~TempDir() { fs::remove_all(path); }

    TempDir(const TempDir &) = delete;
    TempDir &operator=(const TempDir &) = delete;
};

std::set<std::string> create_files(const fs::path &dir, size_t count,
                                   const std::string &stem)
{
    std::set<std::string> created;
    fs::create_directories(dir);
    for (size_t i = 0; i < count; ++i) {
        const auto file = dir / (stem + "_" + std::to_string(i) + ".txt");
        std::ofstream{file};
        created.insert(fs::canonical(file).string());
    }
    return created;
}

// Verifies the invariant the ranker relies on and that nothing got lost.
void expect_chunked_index(const fs::path &root,
                          const std::set<std::string> &expected_entries,
                          const std::string &context)
{
    StreamingIndex index;
    indexer::scan_filesystem_streaming({root}, index);

    std::set<std::string> indexed;
    size_t duplicates = 0;
    for (size_t c = 0; c < index.get_available_chunks(); ++c) {
        const auto chunk = index.get_chunk(c);
        expect(chunk->size() <= indexer::MAX_CHUNK_SIZE,
               context + ": chunk " + std::to_string(c) + " has " +
                   std::to_string(chunk->size()) + " entries, limit is " +
                   std::to_string(indexer::MAX_CHUNK_SIZE));
        for (const auto entry : *chunk) {
            if (!indexed.emplace(entry).second) {
                ++duplicates;
            }
        }
    }

    size_t missing = 0;
    std::string first_missing;
    for (const auto &entry : expected_entries) {
        if (!indexed.contains(entry)) {
            if (missing++ == 0) {
                first_missing = entry;
            }
        }
    }
    expect(missing == 0, context + ": " + std::to_string(missing) +
                             " created entries missing from the index" +
                             (missing ? " (e.g. " + first_missing + ")" : ""));
    expect(duplicates == 0, context + ": " + std::to_string(duplicates) +
                                " entries indexed more than once");
}

// Files directly in a root are collected while the roots are expanded, not by
// the per-subtree workers. That path used to emit a single unbounded chunk,
// and a chunk of more than 65535 entries hung the ranker forever.
void test_flat_root_is_chunked()
{
    const TempDir dir("flat");
    const auto files =
        create_files(dir.path, (3 * indexer::MAX_CHUNK_SIZE) + 17, "flat");
    expect_chunked_index(dir.path, files, "flat root");
}

// A few subdirectories are expanded breadth-first before worker threads take
// over, so their files also land in the root chunk(s).
void test_expanded_subdirectories_are_chunked()
{
    const TempDir dir("shallow");
    std::set<std::string> entries;
    for (int d = 0; d < 3; ++d) {
        const auto sub_dir = dir.path / ("sub" + std::to_string(d));
        const auto sub = create_files(sub_dir, indexer::MAX_CHUNK_SIZE + 500,
                                      "sub" + std::to_string(d));
        entries.insert(sub.begin(), sub.end());
        entries.insert(fs::canonical(sub_dir).string());
    }
    expect_chunked_index(dir.path, entries, "expanded subdirectories");
}

// Directories reach the index along three paths: expanded breadth-first
// before the workers start, handed to a worker as its subtree root, or found
// by a worker. Directories on the first two paths used to be skipped, which
// made e.g. ~/projects unsearchable. The fan-out exceeds the number of work
// units (4 x hardware threads) so that all three paths are exercised.
void test_all_directories_are_indexed_once()
{
    const TempDir dir("dirs");
    const size_t top = 20;
    const size_t fanout =
        (4 * std::max(1U, std::thread::hardware_concurrency())) / top + 10;

    std::set<std::string> entries;
    for (size_t t = 0; t < top; ++t) {
        const auto level1 = dir.path / ("top" + std::to_string(t));
        for (size_t f = 0; f < fanout; ++f) {
            const auto level2 = level1 / ("mid" + std::to_string(f));
            const auto level3 = level2 / "leaf";
            fs::create_directories(level3);
            std::ofstream{level3 / "file.txt"};
            entries.insert(fs::canonical(level2).string());
            entries.insert(fs::canonical(level3).string());
            entries.insert(fs::canonical(level3 / "file.txt").string());
        }
        entries.insert(fs::canonical(level1).string());
    }
    expect_chunked_index(dir.path, entries, "nested directories");
}

// rank() backs the `>` and `!` searches. The first item not matching used to
// read front() of the still-empty heap. Negative scores are matches too.
void test_rank_skips_non_matches()
{
    const std::vector<std::string> items = {"firefox", "terminal", "files",
                                            "text editor"};
    const auto score = [](const std::string &item) -> std::optional<float> {
        if (item == "firefox") {
            return std::nullopt; // first item doesn't match
        }
        if (item == "text editor") {
            return -3.0F; // a match with a negative score
        }
        return item == "terminal" ? 5.0F : 1.0F;
    };

    const auto ranked = rank(items, score, items.size());
    expect(ranked.size() == 3, "rank() returns every match, incl. negative");
    expect(ranked.size() == 3 && ranked[0].index == 1 && ranked[1].index == 2 &&
               ranked[2].index == 3,
           "rank() orders matches by descending score");

    expect(rank(items, score, 2).size() == 2, "rank() honours n");
    expect(rank(items, score, 0).empty(), "rank() with n == 0 is empty");
    expect(rank(std::vector<std::string>{"firefox"}, score, 3).empty(),
           "rank() with no matches is empty");
}

// End to end: the ranker must finish and find a file that sits beyond the
// first MAX_CHUNK_SIZE entries.
void test_ranker_finds_file_in_large_root()
{
    const TempDir dir("ranker");
    create_files(dir.path, (2 * indexer::MAX_CHUNK_SIZE) + 100, "bulk");
    const auto needle = dir.path / "zz_needle_unique.txt";
    std::ofstream{needle};

    StreamingIndex index;
    indexer::scan_filesystem_streaming({dir.path}, index);

    LastWriterWinsSlot<ResultUpdate> slot;
    // Leaked deliberately: if the ranker hangs, its destructor would block on
    // join() and the test would never report.
    auto *ranker = new StreamingRanker(index, slot);
    ranker->update_request("zzneedleunique", 5);

    const auto deadline =
        std::chrono::steady_clock::now() + std::chrono::seconds(10);
    while (std::chrono::steady_clock::now() < deadline) {
        ResultUpdate update;
        if (slot.try_read(update) && update.scan_complete) {
            expect(!update.results.empty() &&
                       update.results.front().path ==
                           fs::canonical(needle).string(),
                   "ranker returns the unique file as top result");
            delete ranker;
            return;
        }
        std::this_thread::sleep_for(std::chrono::milliseconds(5));
    }

    ++checks;
    ++failures;
    std::printf("FAIL [ranker produced no final result within 10s]\n");
    std::fflush(stdout);
    std::_Exit(EXIT_FAILURE);
}

} // namespace

int main()
{
    test_flat_root_is_chunked();
    test_expanded_subdirectories_are_chunked();
    test_all_directories_are_indexed_once();
    test_rank_skips_non_matches();
    test_ranker_finds_file_in_large_root();

    std::printf("\n%d checks, %d failure(s)\n", checks, failures);
    return failures == 0 ? EXIT_SUCCESS : EXIT_FAILURE;
}
