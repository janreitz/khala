#pragma once

#include <cstdint>
#include <optional>
#include <string>
#include <string_view>
#include <vector>

namespace fuzzy {

// Fuzzy scoring functions
// The functions expect lowercase queries and do not perform case conversion internally.
float fuzzy_score(std::string_view path, std::string_view query);
float fuzzy_score_2(std::string_view path, std::string_view query);
float fuzzy_score_3(std::string_view path, std::string_view query);
float fuzzy_score_4(std::string_view path, std::string_view query);

// Returns std::nullopt if `query` is not a (case-insensitive) subsequence of
// `path`, otherwise the match score. Scores only order matches against each
// other: they can be negative, and there is no threshold that separates good
// from bad matches. Whether something matches is monotonic under query
// extension (a match for "foo" is always a match for "fo"); the score is not.
std::optional<float> fuzzy_score_5(std::string_view path,
                                   std::string_view query);
std::optional<float> fuzzy_score_5_simd(std::string_view path,
                                        std::string_view query);

// Find match positions for highlighting (no scoring)
// Query parameter must be pre-lowercased
std::vector<size_t> fuzzy_match(std::string_view path, std::string_view query);
std::vector<size_t> fuzzy_match_optimal(std::string_view path, std::string_view query);

}