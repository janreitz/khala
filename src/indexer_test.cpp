// Tests for the streaming indexer's chunking and its interaction with the
// ranker. Creates a temporary directory tree; run via `ctest` or directly.

#include "indexer.h"
#include "lastwriterwinsslot.h"
#include "ranker.h"
#include "streamingindex.h"

#include <chrono>
#include <cstdio>
#include <cstdlib>
#include <filesystem>
#include <fstream>
#include <set>
#include <string>
#include <thread>
#include <unistd.h>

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
                                            std::to_string(::getpid())))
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
                          const std::set<std::string> &expected_files,
                          const std::string &context)
{
    StreamingIndex index;
    indexer::scan_filesystem_streaming({root}, index);

    std::set<std::string> indexed;
    for (size_t c = 0; c < index.get_available_chunks(); ++c) {
        const auto chunk = index.get_chunk(c);
        expect(chunk->size() <= indexer::MAX_CHUNK_SIZE,
               context + ": chunk " + std::to_string(c) + " has " +
                   std::to_string(chunk->size()) + " entries, limit is " +
                   std::to_string(indexer::MAX_CHUNK_SIZE));
        for (const auto entry : *chunk) {
            indexed.emplace(entry);
        }
    }

    size_t missing = 0;
    for (const auto &file : expected_files) {
        if (!indexed.contains(file)) {
            ++missing;
        }
    }
    expect(missing == 0, context + ": " + std::to_string(missing) +
                             " created file(s) missing from the index");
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
    std::set<std::string> files;
    for (int d = 0; d < 3; ++d) {
        const auto sub =
            create_files(dir.path / ("sub" + std::to_string(d)),
                         indexer::MAX_CHUNK_SIZE + 500, "sub" + std::to_string(d));
        files.insert(sub.begin(), sub.end());
    }
    expect_chunked_index(dir.path, files, "expanded subdirectories");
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
    test_ranker_finds_file_in_large_root();

    std::printf("\n%d checks, %d failure(s)\n", checks, failures);
    return failures == 0 ? EXIT_SUCCESS : EXIT_FAILURE;
}
