// Phase 4 parity benchmark, the C++ half of
// rust/crates/khala-core/examples/parity_bench.rs; see there for the output
// format. Built on demand: cmake --build build --target parity_bench
//
// The C++ ranker has no wake-up callback (the UI polls the slot every frame),
// so this polls the slot every 20 us; that adds at most ~0.02 ms per
// measurement.

#include "lastwriterwinsslot.h"
#include "indexer.h"
#include "ranker.h"
#include "streamingindex.h"

#include <chrono>
#include <cstdio>
#include <fstream>
#include <memory>
#include <string>
#include <thread>
#include <vector>

static const std::vector<std::string> SESSION = {
    "s",     "sr",    "src",   "src/",  "src/m",  "src/ma",  "src/mai",
    "src/main", "src/mai", "src/ma", "src/m", "src/", "src", "sr",
    "s",     "c",     "co",    "con",   "conf",   "confi",   "config",
    "p",     "py",    "pyt",   "pyth",  "pytho",  "python",  "python3",
};

static double ms_since(std::chrono::steady_clock::time_point t)
{
    return std::chrono::duration<double, std::milli>(
               std::chrono::steady_clock::now() - t)
        .count();
}

static std::string status_field(const std::string &name)
{
    std::ifstream status("/proc/self/status");
    std::string line;
    while (std::getline(status, line)) {
        if (line.rfind(name, 0) == 0) {
            size_t start = line.find_first_not_of(" \t", name.size());
            size_t end = line.find_first_of(" \t", start);
            return line.substr(start, end - start);
        }
    }
    return "0";
}

int main(int argc, char **argv)
{
    std::string root = argc > 1 ? argv[1] : "/usr";
    int index_runs = argc > 2 ? std::stoi(argv[2]) : 5;
    int session_runs = argc > 3 ? std::stoi(argv[3]) : 20;
    const std::set<fs::path> ignore_dirs = {"/proc"};
    const std::set<std::string> ignore_dir_names = {
        ".git", ".hg", ".idea", ".svn", ".vscode", "__pycache__", "env",
        "node_modules"};

    auto index = std::make_unique<StreamingIndex>();
    for (int r = 0; r < std::max(index_runs, 1); ++r) {
        index = std::make_unique<StreamingIndex>();
        auto start = std::chrono::steady_clock::now();
        indexer::scan_filesystem_streaming({root}, *index, ignore_dirs,
                                           ignore_dir_names);
        std::printf("index %.3f %zu\n", ms_since(start),
                    index->get_total_files());
    }

    for (int r = 0; r < session_runs; ++r) {
        LastWriterWinsSlot<ResultUpdate> slot;
        StreamingRanker ranker(*index, slot);
        for (const auto &query : SESSION) {
            ResultUpdate update;
            while (slot.try_read(update)) {
            }
            auto start = std::chrono::steady_clock::now();
            ranker.update_request(query, 40);
            for (;;) {
                if (slot.try_read(update) && update.query == query &&
                    update.scan_complete) {
                    break;
                }
                if (ms_since(start) > 30000) {
                    std::fprintf(stderr, "ranker timed out\n");
                    return 1;
                }
                std::this_thread::sleep_for(std::chrono::microseconds(20));
            }
            std::printf("key %s %.3f\n", query.c_str(), ms_since(start));
        }
    }
    std::printf("mem %s %s\n", status_field("VmRSS:").c_str(),
                status_field("VmHWM:").c_str());
}
