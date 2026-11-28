#include "streamingindex.h"
#include "packed_strings.h"
#include <cstddef>
#include <memory>
#include <mutex>
#include <utility>

void StreamingIndex::add_chunk(PackedStrings &&chunk)
{
    if (chunk.empty())
        return;

    auto shared_chunk = std::make_shared<const PackedStrings>(std::move(chunk));
    {
        const std::lock_guard lock(mutex_);
        total_files_ += shared_chunk->size();
        chunks_.push_back(std::move(shared_chunk));
    }
    // This signifies a resource becoming available
    // Only one thread waiting for chunks needs to be notified
    chunk_available_.notify_one();
}

void StreamingIndex::mark_scan_complete()
{
    {
        const std::lock_guard lock(mutex_);
        scan_complete_ = true;
    }
    // This signifies a state change
    // All threads waiting for chunks need to be notified
    chunk_available_.notify_all();
}

bool StreamingIndex::is_scan_complete() const
{
    const std::lock_guard lock(mutex_);
    return scan_complete_;
}

size_t StreamingIndex::get_available_chunks() const
{
    const std::lock_guard lock(mutex_);
    return chunks_.size();
}

size_t StreamingIndex::get_total_files() const
{
    const std::lock_guard<std::mutex> lock(mutex_);
    return total_files_;
}

std::shared_ptr<const PackedStrings>
StreamingIndex::get_chunk(size_t index) const
{
    const std::lock_guard lock(mutex_);
    if (index >= chunks_.size())
        return nullptr;
    return chunks_[index];
}

void StreamingIndex::refresh(IndexSnapshot &snapshot) const
{
    const std::lock_guard lock(mutex_);
    if (snapshot.generation != generation_) {
        snapshot.chunks.clear();
        snapshot.generation = generation_;
    }
    snapshot.chunks.insert(
        snapshot.chunks.end(),
        chunks_.begin() + static_cast<std::ptrdiff_t>(snapshot.chunks.size()),
        chunks_.end());
    snapshot.scan_complete = scan_complete_;
    snapshot.total_files = total_files_;
}

void StreamingIndex::wait_for_changes(
    size_t known_chunks, uint64_t known_generation,
    const std::function<bool()> &interrupted) const
{
    std::unique_lock lock(mutex_);
    chunk_available_.wait(lock, [&] {
        return generation_ != known_generation ||
               chunks_.size() > known_chunks || scan_complete_ || interrupted();
    });
}

void StreamingIndex::wake_waiters() const
{
    // Taking the lock orders this after any waiter's predicate check, so a
    // condition set before calling this can't be missed between that check
    // and the waiter going to sleep.
    {
        const std::lock_guard lock(mutex_);
    }
    chunk_available_.notify_all();
}

void StreamingIndex::clear()
{
    {
        const std::lock_guard lock(mutex_);
        chunks_.clear();
        total_files_ = 0;
        scan_complete_ = false;
        ++generation_;
    }
    // Wake waiters so they notice the generation change
    chunk_available_.notify_all();
}