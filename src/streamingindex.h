#pragma once

#include "packed_strings.h"

#include <condition_variable>
#include <cstdint>
#include <functional>
#include <memory>
#include <mutex>
#include <vector>

// A consistent view of the index: the chunk list, the generation it belongs
// to, and the scan state, all read under one lock. Holding the chunk pointers
// keeps their contents alive even if the index is cleared meanwhile.
struct IndexSnapshot {
    std::vector<std::shared_ptr<const PackedStrings>> chunks;
    uint64_t generation = 0;
    bool scan_complete = false;
    size_t total_files = 0;
};

class StreamingIndex
{
  private:
    std::vector<std::shared_ptr<const PackedStrings>> chunks_;
    mutable std::mutex mutex_;
    mutable std::condition_variable chunk_available_;
    size_t total_files_{0};
    bool scan_complete_{false};
    // Incremented by clear(). Chunk indices are only meaningful within one
    // generation: after a clear, index N refers to a different chunk.
    uint64_t generation_{0};

  public:
    StreamingIndex() = default;

    StreamingIndex(const StreamingIndex &) = delete;
    StreamingIndex &operator=(const StreamingIndex &) = delete;
    StreamingIndex(StreamingIndex &&) = delete;
    StreamingIndex &operator=(StreamingIndex &&) = delete;

    void add_chunk(PackedStrings &&chunk);
    void mark_scan_complete();
    [[nodiscard]] bool is_scan_complete() const;
    [[nodiscard]] size_t get_available_chunks() const;
    [[nodiscard]] size_t get_total_files() const;
    [[nodiscard]] std::shared_ptr<const PackedStrings>
    get_chunk(size_t chunk_index) const;
    // Brings `snapshot` up to date. Within a generation, only chunks added
    // since the last refresh are copied; across generations it's rebuilt.
    void refresh(IndexSnapshot &snapshot) const;
    // Blocks until the index has more than `known_chunks` chunks, the scan
    // completes, the index is cleared (generation changes), or `interrupted`
    // returns true. Whoever makes `interrupted` true must call wake_waiters().
    void wait_for_changes(size_t known_chunks, uint64_t known_generation,
                          const std::function<bool()> &interrupted) const;
    void wake_waiters() const;

    void clear();
};