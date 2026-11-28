#include "ranker.h"
#include "fuzzy.h"
#include "lastwriterwinsslot.h"
#include "logger.h"
#include "parallel.h"
#include "streamingindex.h"

#include <algorithm>
#include <array>
#include <atomic>
#include <cassert>
#include <chrono>
#include <cstddef>
#include <mutex>
#include <string>
#include <thread>
#include <utility>
#include <vector>

StreamingRanker::StreamingRanker(StreamingIndex &index,
                                 LastWriterWinsSlot<ResultUpdate> &results)
    : streaming_index_(index), result_updates_(results),
      worker_thread_([this]() { run(); })
{
}

StreamingRanker::~StreamingRanker()
{
    should_exit_.store(true, std::memory_order_release);
    state_cv_.notify_all();
    streaming_index_.wake_waiters();
    if (worker_thread_.joinable()) {
        worker_thread_.join();
    }
}

void StreamingRanker::pause()
{
    active_.store(false, std::memory_order_release);
    state_cv_.notify_one();
    streaming_index_.wake_waiters();
}

void StreamingRanker::resume()
{
    active_.store(true, std::memory_order_release);
    query_changed_.store(true, std::memory_order_release);
    state_cv_.notify_one();
    streaming_index_.wake_waiters();
}

void StreamingRanker::update_query(std::string query)
{
    {
        const std::lock_guard lock(state_mutex_);
        ranker_request_.query = std::move(query);
        query_changed_.store(true, std::memory_order_release);
        state_cv_.notify_one();
    }
    streaming_index_.wake_waiters();
}

void StreamingRanker::update_requested_count(size_t count)
{
    {
        const std::lock_guard lock(state_mutex_);
        ranker_request_.requested_count = count;
        query_changed_.store(true, std::memory_order_release);
        state_cv_.notify_one();
    }
    streaming_index_.wake_waiters();
}

void StreamingRanker::update_request(std::string query, size_t count)
{
    {
        const std::lock_guard lock(state_mutex_);
        ranker_request_.query = std::move(query);
        ranker_request_.requested_count = count;
        query_changed_.store(true, std::memory_order_release);
        state_cv_.notify_one();
    }
    streaming_index_.wake_waiters();
}

void StreamingRanker::run()
{
    while (!should_exit_.load(std::memory_order_relaxed)) {
        // Wait when inactive
        {
            std::unique_lock lock(state_mutex_);
            state_cv_.wait(lock, [this]() {
                return active_.load(std::memory_order_acquire) ||
                       should_exit_.load(std::memory_order_acquire);
            });
        }

        if (should_exit_.load(std::memory_order_acquire)) {
            break;
        }

        bool changed = false;

        // Cached matches identify paths by chunk index, which is only
        // meaningful within one index generation. Drop them after a clear.
        const auto known_generation = snapshot_.generation;
        streaming_index_.refresh(snapshot_);
        if (snapshot_.generation != known_generation) {
            refinement_stack_.clear();
            changed = true;
        }

        if (query_changed_.exchange(false, std::memory_order_acq_rel) ||
            refinement_stack_.empty()) {
            RankerRequest request;
            {
                const std::lock_guard lock(state_mutex_);
                request = ranker_request_;
            }
            requested_count_ = request.requested_count;
            select_query(request.query);
            set_requested_count(request.requested_count);
            changed = true;
        }

        // Extend the current query's matches to chunks indexed since
        auto &state = current();
        const size_t covered_chunks = state.matches.size();
        const size_t available_chunks = snapshot_.chunks.size();
        if (covered_chunks < available_chunks) {
            append_matches(state, score_chunks(state.query, covered_chunks,
                                               available_chunks));
            changed = true;
        }

        if (changed || (snapshot_.scan_complete && !last_update_complete_)) {
            report_results();
        }

        if (snapshot_.scan_complete) {
            // Wait for next query or state change
            std::unique_lock lock(state_mutex_);
            state_cv_.wait(lock, [this]() {
                return !active_.load(std::memory_order_acquire) ||
                       query_changed_.load(std::memory_order_acquire) ||
                       should_exit_.load(std::memory_order_acquire);
            });
        } else {
            streaming_index_.wait_for_changes(
                available_chunks, snapshot_.generation, [this] {
                    return query_changed_.load(std::memory_order_acquire) ||
                           !active_.load(std::memory_order_acquire) ||
                           should_exit_.load(std::memory_order_acquire);
                });
        }
    }
}

void StreamingRanker::select_query(const std::string &query)
{
    if (query.empty()) {
        // The empty query shows no results; nothing is worth keeping.
        refinement_stack_.clear();
        refinement_stack_.push_back(QueryState{});
        return;
    }

    // Keep only entries whose query is a prefix of the new one. The empty
    // query matches everything, so it's never a useful refinement base.
    while (!refinement_stack_.empty() &&
           (refinement_stack_.back().query.empty() ||
            !query.starts_with(refinement_stack_.back().query))) {
        refinement_stack_.pop_back();
    }

    if (!refinement_stack_.empty() && refinement_stack_.back().query == query) {
        // Backspaced to (or resumed with) a query we already have
        return;
    }

    QueryState next;
    next.query = query;
    next.top_capacity = std::max(RANKING_HEAP_CAPACITY, requested_count_);
    if (!refinement_stack_.empty()) {
        append_matches(next, refine(refinement_stack_.back(), query));
    }
    // Chunks the base didn't cover yet are scanned by the caller
    refinement_stack_.push_back(std::move(next));
}

void StreamingRanker::set_requested_count(size_t count)
{
    auto &state = current();
    if (count <= state.top_capacity) {
        return;
    }
    // If the heap is full, it may have dropped matches the larger count now
    // needs. Grow geometrically so scrolling doesn't re-rank on every step.
    const bool heap_was_full = state.top.size() >= state.top_capacity;
    state.top_capacity = std::max(count, 2 * state.top_capacity);
    if (heap_was_full) {
        rebuild_top(state);
    }
}

namespace
{
// Collects matches in a fixed buffer and copies them out once, so each
// chunk's vector is allocated exactly once at its final size. These vectors
// are kept for the lifetime of a query state, so over-allocation would add up.
template <typename T, size_t N> struct MatchBuffer {
    std::array<T, N> items;
    size_t size = 0;

    void push_back(const T &item) { items[size++] = item; }
    std::vector<T> take()
    {
        std::vector<T> out(items.begin(),
                           items.begin() + static_cast<std::ptrdiff_t>(size));
        size = 0;
        return out;
    }
};

double elapsed_ms(std::chrono::steady_clock::time_point since)
{
    return std::chrono::duration<double, std::milli>(
               std::chrono::steady_clock::now() - since)
        .count();
}
} // namespace

StreamingRanker::MatchesByChunk
StreamingRanker::score_chunks(const std::string &query, size_t first_chunk,
                              size_t last_chunk) const
{
    MatchesByChunk result(last_chunk - first_chunk);
    if (query.empty()) {
        // The empty query shows no results, but still covers the chunks
        return result;
    }

    const auto start_time = std::chrono::steady_clock::now();
    parallel::parallel_for(first_chunk, last_chunk, [&](size_t chunk_idx) {
        const auto &chunk = *snapshot_.chunks[chunk_idx];
        const auto chunk_size = chunk.size();
        assert(chunk_size <= indexer::MAX_CHUNK_SIZE);

        MatchBuffer<ChunkMatch, indexer::MAX_CHUNK_SIZE> buffer;
        for (decltype(ChunkMatch::local_idx) i = 0; i < chunk_size; ++i) {
            // Every match is kept; the score only orders them. Filtering on
            // the score would break refinement, which relies on extending the
            // query only ever shrinking the match set.
            if (const auto score =
                    fuzzy::fuzzy_score_5_simd(chunk.at(i), query)) {
                buffer.push_back({.local_idx = i, .score = *score});
            }
        }
        result[chunk_idx - first_chunk] = buffer.take();
    });

    LOG_DEBUG("Scanned %zu chunks for '%s' in %.2fms", last_chunk - first_chunk,
              query.c_str(), elapsed_ms(start_time));
    return result;
}

StreamingRanker::MatchesByChunk
StreamingRanker::refine(const QueryState &base, const std::string &query) const
{
    // Spawning threads costs a few hundred microseconds; below this many
    // candidates, scoring them on one thread is faster.
    constexpr size_t PARALLEL_REFINE_THRESHOLD = 4096;

    const auto start_time = std::chrono::steady_clock::now();
    MatchesByChunk result(base.matches.size());
    const size_t threads = base.match_count < PARALLEL_REFINE_THRESHOLD
                               ? 1
                               : std::thread::hardware_concurrency();

    parallel::parallel_for(
        0, base.matches.size(),
        [&](size_t chunk_idx) {
            const auto &candidates = base.matches[chunk_idx];
            if (candidates.empty()) {
                return;
            }
            const auto &chunk = *snapshot_.chunks[chunk_idx];

            MatchBuffer<ChunkMatch, indexer::MAX_CHUNK_SIZE> buffer;
            for (const auto &candidate : candidates) {
                if (const auto score = fuzzy::fuzzy_score_5_simd(
                        chunk.at(candidate.local_idx), query)) {
                    buffer.push_back(
                        {.local_idx = candidate.local_idx, .score = *score});
                }
            }
            result[chunk_idx] = buffer.take();
        },
        threads);

    LOG_DEBUG("Refined '%s' (%zu matches) to '%s' in %.2fms",
              base.query.c_str(), base.match_count, query.c_str(),
              elapsed_ms(start_time));
    return result;
}

void StreamingRanker::push_top(QueryState &state, const RankedMatch &match)
{
    constexpr auto MinHeapCmp = std::greater<RankedMatch>{};
    if (state.top.size() < state.top_capacity) {
        state.top.push_back(match);
        std::push_heap(state.top.begin(), state.top.end(), MinHeapCmp);
    } else if (match.score > state.top.front().score) {
        std::pop_heap(state.top.begin(), state.top.end(), MinHeapCmp);
        state.top.back() = match; // Overwrite lowest scoring match
        std::push_heap(state.top.begin(), state.top.end(), MinHeapCmp);
    }
}

void StreamingRanker::append_matches(QueryState &state,
                                     MatchesByChunk &&matches)
{
    for (auto &chunk_matches : matches) {
        const auto chunk_idx = static_cast<uint32_t>(state.matches.size());
        state.match_count += chunk_matches.size();
        for (const auto &match : chunk_matches) {
            push_top(state, {.chunk_idx = chunk_idx,
                             .local_idx = match.local_idx,
                             .score = match.score});
        }
        state.matches.push_back(std::move(chunk_matches));
    }
}

void StreamingRanker::rebuild_top(QueryState &state)
{
    state.top.clear();
    for (size_t chunk_idx = 0; chunk_idx < state.matches.size(); ++chunk_idx) {
        for (const auto &match : state.matches[chunk_idx]) {
            push_top(state, {.chunk_idx = static_cast<uint32_t>(chunk_idx),
                             .local_idx = match.local_idx,
                             .score = match.score});
        }
    }
}

void StreamingRanker::report_results()
{
    const auto &state = current();
    const size_t n = std::min(requested_count_, state.top.size());

    // Sort a copy: the heap has to stay intact for later chunks
    auto best = state.top;
    std::partial_sort(best.begin(),
                      best.begin() + static_cast<std::ptrdiff_t>(n), best.end(),
                      std::greater<RankedMatch>{});
    best.resize(n);

    ResultUpdate update;
    update.results.reserve(n);
    for (const auto &match : best) {
        const auto &chunk = *snapshot_.chunks[match.chunk_idx];
        assert(match.local_idx < chunk.size());
        update.results.push_back(
            FileResult{.path = std::string(chunk.at(match.local_idx)),
                       .score = match.score});
    }
    update.query = state.query;
    update.scan_complete = snapshot_.scan_complete &&
                           state.matches.size() == snapshot_.chunks.size();
    update.total_files = snapshot_.total_files;
    update.processed_chunks = state.matches.size();
    update.total_available_results = state.match_count;

    last_update_complete_ = update.scan_complete;
    result_updates_.write(std::move(update));
}
