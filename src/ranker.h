#pragma once

#include "indexer.h"
#include "streamingindex.h"

#include <algorithm>
#include <atomic>
#include <condition_variable>
#include <cstdint>
#include <limits>
#include <mutex>
#include <optional>
#include <string>
#include <thread>
#include <utility>
#include <vector>

// Forward declarations
class StreamingIndex;
template <typename T> class LastWriterWinsSlot;

// Basic ranking result with index and score
struct RankResult {
    size_t index;
    float score;

    bool operator>(const RankResult &other) const
    {
        return score > other.score;
    }
    bool operator<(const RankResult &other) const
    {
        return score < other.score;
    }
};

// Sequential top-n ranking using a min-heap. `scoring_function` returns
// std::optional<float>: items without a score don't match and are skipped;
// every item that does match competes on score, including negative scores.
template <typename ContainerT, typename ScoreFn>
std::vector<RankResult> rank(const ContainerT &data, ScoreFn scoring_function,
                             size_t n)
{
    std::vector<RankResult> top_n;
    if (n == 0) {
        return top_n;
    }
    top_n.reserve(n);

    // Manual heap instead of priority_queue to avoid creating a new vector for
    // return. front() is the lowest score currently kept.
    constexpr auto MinHeapCompare = std::greater<>{};
    for (size_t i = 0; i < data.size(); ++i) {
        const std::optional<float> s = scoring_function(data.at(i));
        if (!s) {
            continue;
        }
        if (top_n.size() < n) {
            top_n.push_back({i, *s});
            std::push_heap(top_n.begin(), top_n.end(), MinHeapCompare);
        } else if (top_n.front().score < *s) {
            std::pop_heap(top_n.begin(), top_n.end(), MinHeapCompare);
            top_n.back() = {i, *s};
            std::push_heap(top_n.begin(), top_n.end(), MinHeapCompare);
        }
    }

    std::sort(top_n.begin(), top_n.end(), std::greater<>{}); // descending
    return top_n;
}

// File search result with actual path and score
struct FileResult {
    std::string path;
    float score;

    bool operator>(const FileResult &other) const
    {
        return score > other.score;
    }
};

// Ranker request state
struct RankerRequest {
    std::string query;
    size_t requested_count = 0;
};

// Update message from ranker to UI
struct ResultUpdate {
    std::vector<FileResult> results;
    bool scan_complete = false;
    size_t total_files = 0;
    size_t processed_chunks = 0;
    size_t total_available_results = 0; // Total number of matches
    // The query these results belong to. Updates for an older query may still
    // arrive after the query changed; consumers can use this to tell them
    // apart.
    std::string query;

    ResultUpdate() = default;
    ResultUpdate(std::vector<FileResult> &&results_)
        : results(std::move(results_))
    {
    }
};

// Streaming ranker with persistent state for optimized scrolling
class StreamingRanker
{

  public:
    StreamingRanker(StreamingIndex &index,
                    LastWriterWinsSlot<ResultUpdate> &results);
    ~StreamingRanker();

    // Disable copy and move
    StreamingRanker(const StreamingRanker &) = delete;
    StreamingRanker &operator=(const StreamingRanker &) = delete;
    StreamingRanker(StreamingRanker &&) = delete;
    StreamingRanker &operator=(StreamingRanker &&) = delete;

    // Public API for controlling the ranker
    void pause();
    void resume();
    void update_query(std::string query);
    void update_requested_count(size_t count);
    void update_request(std::string query, size_t count);

  private:
    // References to shared state
    StreamingIndex &streaming_index_;
    LastWriterWinsSlot<ResultUpdate> &result_updates_;

    // Owned synchronization primitives
    std::mutex state_mutex_;
    std::condition_variable state_cv_;
    std::atomic_bool query_changed_{true}; // Signal initial processing
    std::atomic_bool active_{true};
    std::atomic_bool should_exit_{false};

    // Request state, written by the UI thread under state_mutex_
    RankerRequest ranker_request_{"", 0};

    // Everything below is owned by the worker thread.

    // Keep at least this many top results, so scrolling doesn't require
    // re-ranking. The heap grows beyond this if more results are requested.
    static constexpr size_t RANKING_HEAP_CAPACITY = 1024;

    // A match inside one chunk; the chunk is implied by where it's stored.
    struct ChunkMatch {
        uint16_t local_idx;
        float score;
    };
    static_assert(
        indexer::MAX_CHUNK_SIZE <=
            std::numeric_limits<decltype(ChunkMatch::local_idx)>::max(),
        "local index type can't represent all local chunk indices");
    using MatchesByChunk = std::vector<std::vector<ChunkMatch>>;

    // A match anywhere in the index, as kept in the top-results heap.
    struct RankedMatch {
        uint32_t chunk_idx;
        uint16_t local_idx;
        float score;

        bool operator>(const RankedMatch &other) const
        {
            return score > other.score;
        }
    };

    // All matches of one query over the first `matches.size()` chunks of the
    // index, plus the best of them.
    struct QueryState {
        std::string query;
        MatchesByChunk matches;
        size_t match_count = 0;
        // Min-heap of the best matches, at most top_capacity entries
        std::vector<RankedMatch> top;
        size_t top_capacity = RANKING_HEAP_CAPACITY;
    };

    // One entry per query the user typed on the way to the current query:
    // each entry's query is a prefix of the next one's, and the back is the
    // current query. Since matching is monotonic under query extension, a
    // longer query only needs to re-check the matches of a prefix. Backspacing
    // pops back to an entry whose results are already known.
    // The empty query is stored as an entry without matches and is never used
    // as a refinement base (it matches everything).
    std::vector<QueryState> refinement_stack_;
    size_t requested_count_ = 0;

    // The chunks the state above refers to. Refreshed every iteration; when its
    // generation changes, all cached state is discarded.
    IndexSnapshot snapshot_;
    bool last_update_complete_ = false;

    std::thread worker_thread_;

    // Helper methods
    void run(); // Main worker loop
    QueryState &current() { return refinement_stack_.back(); }
    void select_query(const std::string &query);
    void set_requested_count(size_t count);
    MatchesByChunk score_chunks(const std::string &query, size_t first_chunk,
                                size_t last_chunk) const;
    MatchesByChunk refine(const QueryState &base,
                          const std::string &query) const;
    static void push_top(QueryState &state, const RankedMatch &match);
    static void append_matches(QueryState &state, MatchesByChunk &&matches);
    static void rebuild_top(QueryState &state);
    void report_results();
};
