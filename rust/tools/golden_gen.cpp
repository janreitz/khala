// Generates the golden data the Rust port is tested against, by running the
// C++ implementation. Build via CMake (target `golden_gen`), run with the
// output directory, usually `rust/goldens`:
//
//   cmake --build build --target golden_gen && build/golden_gen rust/goldens
//
// Formats are described in rust/goldens/README.md. Everything is
// deterministic (fixed seeds), so regenerating without C++ changes gives
// identical files.

#include "actions.h"
#include "config.h"
#include "fuzzy.h"
#include "types.h"
#include "ui.h"
#include "utility.h"

#include <algorithm>
#include <cstdio>
#include <filesystem>
#include <fstream>
#include <functional>
#include <iostream>
#include <random>
#include <set>
#include <sstream>
#include <string>
#include <variant>
#include <vector>

namespace fs = std::filesystem;

// Defined in src/config.cpp, not declared in a header
std::optional<ui::KeyboardEvent> parse_hotkey(const std::string &hotkey_str);

namespace
{

// ---------------------------------------------------------------------------
// Fuzzy matching and highlighting
// ---------------------------------------------------------------------------

constexpr size_t CORPUS_SIZE = 5000;
constexpr size_t TOP_N = 50;
constexpr size_t HIGHLIGHTS_PER_QUERY = 20;

std::vector<std::string> make_corpus(std::mt19937 &rng)
{
    // A mix of realistic segments and edge cases: case changes (camelCase
    // boundaries), separators the scorer treats as word boundaries, repeated
    // letters, non-ASCII UTF-8, spaces, dotfiles, very long names.
    static const std::vector<std::string> segments = {
        "home",       "user",          "projects",   "khala",
        "src",        "util",         "main",       "include",
        "build",      "docs",         "Readme",     "CMakeLists",
        "lib",        "test_data",    "assets",     "fonts",
        "Makefile",   "config",       "notes",      "archive",
        "2024",       "photos",       "my-app",     "SrcUtil",
        "a",          "zz",           "backup~",    "[old]",
        "x.y.z",      "LICENSE",      "node_modules", "Übersicht",
        "café",       "日本語",       "My Documents", ".config",
        ".git",       "aaaaaaaa",     "abcabcabc",  "FooBarBaz",
        "fooBar",     "foo_bar",      "foo-bar",    "foo.bar",
        "streamingindex", "StreamingRanker", "ranker_test", "fuzzy",
        "verylongdirectorynamethatkeepsgoingandgoing", "q", "Q", "-",
    };
    static const std::vector<std::string> extensions = {
        "", ".cpp", ".h", ".txt", ".md", ".json", ".tar.gz", ".ini", ".rs",
        ".PNG"};

    std::set<std::string> seen;
    std::vector<std::string> paths;
    while (paths.size() < CORPUS_SIZE) {
        std::string path;
        const size_t depth = 1 + (rng() % 8);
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

std::vector<std::string> make_queries(const std::vector<std::string> &corpus,
                                      std::mt19937 &rng)
{
    std::vector<std::string> queries = {
        "",   "a",    "s",       "src",    "srcutil", "readme",
        "cmakelists.txt",        "fb",     "foobar",  "f_b",
        "...", "/",   "//",      "a/b",    "zzz",     "qq",
        "ü",  "übersicht",       "日本",   "café",    "my doc",
        "~",  "[",    "[old]",   "-",      "x.y",     ".git",
        "aaaaaaaaa",             "abcabcabcabc",      "khalasrcmain",
    };
    // Random subsequences of corpus paths: guaranteed to match something
    for (int i = 0; i < 90; ++i) {
        const auto &path = corpus[rng() % corpus.size()];
        const size_t len = 1 + (rng() % std::min<size_t>(12, path.size()));
        std::vector<size_t> positions(path.size());
        for (size_t p = 0; p < path.size(); ++p) {
            positions[p] = p;
        }
        std::shuffle(positions.begin(), positions.end(), rng);
        positions.resize(len);
        std::sort(positions.begin(), positions.end());
        std::string q;
        for (const auto p : positions) {
            q += path[p];
        }
        queries.push_back(to_lower(q));
    }
    // Random ASCII strings: mostly no matches
    for (int i = 0; i < 40; ++i) {
        const size_t len = 1 + (rng() % 6);
        std::string q;
        for (size_t j = 0; j < len; ++j) {
            q += static_cast<char>('a' + (rng() % 26));
        }
        queries.push_back(q);
    }
    // Remove duplicates, keep order
    std::set<std::string> seen;
    std::vector<std::string> unique;
    for (auto &q : queries) {
        if (seen.insert(q).second) {
            unique.push_back(std::move(q));
        }
    }
    return unique;
}

void write_lines(const fs::path &path, const std::vector<std::string> &lines)
{
    std::ofstream out(path, std::ios::binary);
    for (const auto &line : lines) {
        out << line << '\n';
    }
}

void generate_fuzzy(const fs::path &out_dir)
{
    std::mt19937 rng(20261128);
    const auto corpus = make_corpus(rng);
    const auto queries = make_queries(corpus, rng);

    fs::create_directories(out_dir / "fuzzy");
    fs::create_directories(out_dir / "highlight");
    write_lines(out_dir / "fuzzy" / "corpus.txt", corpus);
    write_lines(out_dir / "fuzzy" / "queries.txt", queries);

    std::ofstream matches(out_dir / "fuzzy" / "matches.tsv", std::ios::binary);
    std::ofstream top(out_dir / "fuzzy" / "top.tsv", std::ios::binary);
    std::ofstream highlights(out_dir / "highlight" / "positions.tsv",
                             std::ios::binary);

    size_t total_matches = 0;
    for (size_t qi = 0; qi < queries.size(); ++qi) {
        const auto &query = queries[qi];

        // Match bitset, bit i = corpus[i], hex, little-endian nibbles
        std::vector<std::pair<float, size_t>> scored;
        std::string hex;
        unsigned nibble = 0;
        for (size_t pi = 0; pi < corpus.size(); ++pi) {
            const auto score = fuzzy::fuzzy_score_5_simd(corpus[pi], query);
            if (score) {
                nibble |= 1U << (pi % 4);
                scored.emplace_back(*score, pi);
            }
            if (pi % 4 == 3 || pi + 1 == corpus.size()) {
                hex += "0123456789abcdef"[nibble];
                nibble = 0;
            }
        }
        total_matches += scored.size();
        matches << qi << '\t' << scored.size() << '\t' << hex << '\n';

        // Reference ranking: best first, ties by corpus index
        std::stable_sort(scored.begin(), scored.end(),
                         [](const auto &a, const auto &b) {
                             return a.first > b.first;
                         });
        for (size_t r = 0; r < std::min(TOP_N, scored.size()); ++r) {
            char score_buf[32];
            std::snprintf(score_buf, sizeof score_buf, "%.9g",
                          static_cast<double>(scored[r].first));
            top << qi << '\t' << r << '\t' << scored[r].second << '\t'
                << score_buf << '\n';
        }

        // Highlight positions for the first matches in corpus order
        if (query.empty()) {
            continue;
        }
        size_t written = 0;
        for (size_t pi = 0;
             pi < corpus.size() && written < HIGHLIGHTS_PER_QUERY; ++pi) {
            const auto positions =
                fuzzy::fuzzy_match_optimal(corpus[pi], query);
            if (positions.empty()) {
                continue;
            }
            highlights << qi << '\t' << pi << '\t';
            for (size_t k = 0; k < positions.size(); ++k) {
                highlights << (k ? "," : "") << positions[k];
            }
            highlights << '\n';
            ++written;
        }
    }
    std::cout << "fuzzy: " << corpus.size() << " paths, " << queries.size()
              << " queries, " << total_matches << " matches\n";
}

// ---------------------------------------------------------------------------
// Config
// ---------------------------------------------------------------------------

std::string fmt_double(double v)
{
    char buf[40];
    std::snprintf(buf, sizeof buf, "%.17g", v);
    return buf;
}

std::string fmt_color(const Color &c)
{
    return fmt_double(c.r) + "," + fmt_double(c.g) + "," + fmt_double(c.b) +
           "," + fmt_double(c.a);
}

std::string action_type_name(ActionType t)
{
    switch (t) {
    case ActionType::File:
        return "file";
    case ActionType::Directory:
        return "directory";
    case ActionType::Utility:
        return "utility";
    }
    return "?";
}

void dump_config(const ConfigLoadResult &result, std::ostream &out)
{
    const auto &c = result.config;
    out << "width_ratio=" << fmt_double(c.width_ratio) << '\n';
    out << "height_ratio=" << fmt_double(c.height_ratio) << '\n';
    out << "x_position=" << fmt_double(c.x_position) << '\n';
    out << "y_position=" << fmt_double(c.y_position) << '\n';
    out << "font_name=" << c.font_name << '\n';
    out << "font_size=" << c.font_size << '\n';
    out << "theme=" << c.theme << '\n';
    out << "color.input_background=" << fmt_color(c.input_background_color)
        << '\n';
    out << "color.background=" << fmt_color(c.background_color) << '\n';
    out << "color.border=" << fmt_color(c.border_color) << '\n';
    out << "color.text=" << fmt_color(c.text_color) << '\n';
    out << "color.selection=" << fmt_color(c.selection_color) << '\n';
    out << "color.selection_text=" << fmt_color(c.selection_text_color)
        << '\n';
    out << "color.description=" << fmt_color(c.description_color) << '\n';
    out << "color.selection_description="
        << fmt_color(c.selection_description_color) << '\n';
    out << "editor=" << c.editor << '\n';
    out << "file_manager=" << c.file_manager << '\n';
    out << "default_shell=" << c.default_shell << '\n';
    out << "quit_on_action=" << (c.quit_on_action ? "true" : "false") << '\n';
    out << "background_mode=" << (c.background_mode ? "true" : "false")
        << '\n';
    out << "hotkey=" << to_string(c.hotkey) << '\n';
    out << "quit_hotkey=" << to_string(c.quit_hotkey) << '\n';
    for (const auto &p : c.index_roots) {
        out << "index_root=" << p.string() << '\n';
    }
    for (const auto &p : c.ignore_dirs) {
        out << "ignore_dir=" << p.string() << '\n';
    }
    for (const auto &n : c.ignore_dir_names) {
        out << "ignore_dir_name=" << n << '\n';
    }
    for (const auto &a : c.custom_actions) {
        out << "custom_action=" << a.title << '|' << a.description << '|'
            << a.shell_cmd << '|' << action_type_name(a.action_type) << '|'
            << (a.stdout_to_clipboard ? "true" : "false") << '|'
            << a.shell.value_or("") << '|'
            << (a.hotkey ? to_string(*a.hotkey) : "") << '\n';
    }
    for (const auto &w : result.warnings) {
        out << "warning=" << w << '\n';
    }
}

void generate_config(const fs::path &out_dir)
{
    const auto inputs_dir = out_dir / "config" / "inputs";
    if (!fs::exists(inputs_dir)) {
        std::cerr << "config: no inputs in " << inputs_dir << '\n';
        return;
    }
    std::vector<fs::path> inputs;
    for (const auto &e : fs::directory_iterator(inputs_dir)) {
        if (e.path().extension() == ".ini") {
            inputs.push_back(e.path());
        }
    }
    std::sort(inputs.begin(), inputs.end());

    const auto work = fs::temp_directory_path() / "khala-golden-config";
    for (const auto &input : inputs) {
        // Fresh config dir per input, so only the installed (repo) commands
        // and themes are found besides the input itself
        fs::remove_all(work);
        fs::create_directories(work);
        const auto config_path = work / "config.ini";
        fs::copy_file(input, config_path);

        const auto result = load_config(config_path);
        const auto stem = input.stem().string();
        std::ofstream dump(out_dir / "config" / (stem + ".parsed"),
                           std::ios::binary);
        dump_config(result, dump);
        result.config.save(out_dir / "config" / (stem + ".saved.ini"));
    }
    // Missing file: created with defaults
    fs::remove_all(work);
    fs::create_directories(work);
    const auto missing = work / "config.ini";
    const auto result = load_config(missing);
    std::ofstream dump(out_dir / "config" / "missing.parsed", std::ios::binary);
    dump_config(result, dump);
    fs::copy_file(missing, out_dir / "config" / "missing.created.ini",
                  fs::copy_options::overwrite_existing);
    fs::remove_all(work);
    std::cout << "config: " << inputs.size() << " inputs + missing file\n";
}

// ---------------------------------------------------------------------------
// State machine transcripts (ui::handle_user_input only, see README)
// ---------------------------------------------------------------------------

std::string event_name(const ui::Event &e)
{
    return std::visit(
        overloaded{
            [](const ui::InputChanged &) { return std::string("InputChanged"); },
            [](const ui::SelectionChanged &) {
                return std::string("SelectionChanged");
            },
            [](const ui::CursorPositionChanged &) {
                return std::string("CursorPositionChanged");
            },
            [](const ui::ActionRequested &a) {
                return "ActionRequested(" +
                       std::to_string(a.command.index()) + ")";
            },
            [](const ui::ContextMenuToggled &) {
                return std::string("ContextMenuToggled");
            },
            [](const ui::ViewportChanged &) {
                return std::string("ViewportChanged");
            },
            [](const ui::ExitRequested &) {
                return std::string("ExitRequested");
            },
            [](const ui::VisibilityToggleRequested &) {
                return std::string("VisibilityToggleRequested");
            },
        },
        e);
}

std::string mode_desc(const ui::AppMode &mode)
{
    return std::visit(
        overloaded{
            [](const ui::FileSearch &m) { return "FileSearch:" + m.query; },
            [](const ui::ContextMenu &m) {
                return "ContextMenu:" + m.selected_file.string();
            },
            [](const ui::AppSearch &m) { return "AppSearch:" + m.query; },
            [](const ui::CommandSearch &m) {
                return "CommandSearch:" + m.query;
            },
            [](const ui::ErrorMode &) { return std::string("Error"); },
        },
        mode);
}

ui::State initial_state(bool background)
{
    ui::State state;
    state.mode = ui::FileSearch{.query = ""};
    state.max_visible_items = 10;
    state.background_mode_active = background;
    for (int i = 0; i < 30; ++i) {
        char name[64];
        std::snprintf(name, sizeof name, "/nonexistent/khala-golden/file_%02d.txt",
                      i);
        const fs::path p(name);
        state.items.push_back(ui::Item{.title = std::string("📄 ") + name,
                                       .description = "",
                                       .path = p,
                                       .command = OpenFileCommand{.path = p},
                                       .hotkey = std::nullopt});
    }
    state.history_queries.push(std::string("first"));
    state.history_queries.push(std::string("second"));
    state.history_queries.push(std::string("third"));
    return state;
}

// A step is either a key ("Key:Down", "Key:Ctrl+3"), text ("Text:ab"), or a
// scroll ("Scroll:Up"/"Scroll:Down"), or the global hotkey ("Hotkey").
std::vector<ui::UserInputEvent> parse_step(const std::string &step)
{
    std::vector<ui::UserInputEvent> out;
    if (step.rfind("Text:", 0) == 0) {
        for (const char c : step.substr(5)) {
            out.emplace_back(ui::KeyboardEvent{.key = ui::KeyCode::Character,
                                               .modifiers =
                                                   ui::KeyModifier::NoModifier,
                                               .character = c});
        }
    } else if (step.rfind("Key:", 0) == 0) {
        // parse_hotkey only knows keys usable in config hotkeys, so the
        // navigation keys are mapped here. Modifiers + those keys aren't
        // needed by the scripts.
        static const std::vector<std::pair<std::string, ui::KeyCode>> nav = {
            {"Up", ui::KeyCode::Up},         {"Down", ui::KeyCode::Down},
            {"Left", ui::KeyCode::Left},     {"Right", ui::KeyCode::Right},
            {"Home", ui::KeyCode::Home},     {"End", ui::KeyCode::End},
            {"Delete", ui::KeyCode::Delete}, {"BackSpace", ui::KeyCode::BackSpace},
        };
        const auto name = step.substr(4);
        const auto it = std::find_if(nav.begin(), nav.end(),
                                     [&](const auto &p) { return p.first == name; });
        if (it != nav.end()) {
            out.emplace_back(ui::KeyboardEvent{.key = it->second,
                                               .modifiers =
                                                   ui::KeyModifier::NoModifier,
                                               .character = std::nullopt});
        } else if (const auto parsed = parse_hotkey(name)) {
            out.emplace_back(*parsed);
        } else {
            std::cerr << "bad key step: " << step << '\n';
            std::exit(1);
        }
    } else if (step == "Scroll:Up" || step == "Scroll:Down") {
        out.emplace_back(ui::MouseScrollEvent{
            .direction = step == "Scroll:Up"
                             ? ui::MouseScrollEvent::Direction::Up
                             : ui::MouseScrollEvent::Direction::Down,
            .position = {0, 0}});
    } else if (step == "Hotkey") {
        out.emplace_back(ui::HotkeyEvent{});
    } else {
        std::cerr << "bad step: " << step << '\n';
        std::exit(1);
    }
    return out;
}

void generate_transcripts(const fs::path &out_dir)
{
    const auto scripts_dir = out_dir / "state" / "scripts";
    if (!fs::exists(scripts_dir)) {
        std::cerr << "state: no scripts in " << scripts_dir << '\n';
        return;
    }
    const Config config; // defaults: no custom actions, quit hotkey Ctrl+Q
    size_t count = 0;
    std::vector<fs::path> scripts;
    for (const auto &e : fs::directory_iterator(scripts_dir)) {
        if (e.path().extension() == ".txt") {
            scripts.push_back(e.path());
        }
    }
    std::sort(scripts.begin(), scripts.end());
    for (const auto &script : scripts) {
        std::ifstream in(script);
        std::string line;
        bool background = false;
        std::vector<std::string> steps;
        while (std::getline(in, line)) {
            if (line.empty() || line[0] == '#') {
                continue;
            }
            if (line == "background") {
                background = true;
                continue;
            }
            steps.push_back(line);
        }

        auto state = initial_state(background);
        std::ofstream out(out_dir / "state" /
                              (script.stem().string() + ".transcript"),
                          std::ios::binary);
        for (const auto &step : steps) {
            std::vector<std::string> events;
            for (const auto &input : parse_step(step)) {
                for (const auto &e :
                     ui::handle_user_input(state, input, config)) {
                    events.push_back(event_name(e));
                }
            }
            out << "step=" << step << '\n';
            out << "events=";
            for (size_t i = 0; i < events.size(); ++i) {
                out << (i ? "," : "") << events[i];
            }
            out << '\n';
            out << "input=" << state.input_buffer << '\n';
            out << "cursor=" << state.cursor_position << '\n';
            out << "mode=" << mode_desc(state.mode) << '\n';
            out << "selected="
                << (state.selected_item_index >= state.items.size()
                        ? std::string("none")
                        : std::to_string(state.selected_item_index))
                << '\n';
            out << "visible_offset=" << state.visible_range_offset << '\n';
            out << "items=" << state.items.size() << '\n';
            out << "first_item="
                << (state.items.empty() ? "" : state.items.front().title)
                << '\n';
            out << "history_index="
                << (state.history_navigation_state
                        ? std::to_string(
                              state.history_navigation_state->history_idx)
                        : std::string("none"))
                << '\n';
            out << '\n';
        }
        ++count;
    }
    std::cout << "state: " << count << " transcripts\n";
}

void replace_in_files(const fs::path &dir, const std::string &from,
                      const std::string &to)
{
    for (const auto &e : fs::directory_iterator(dir)) {
        if (!e.is_regular_file()) {
            continue;
        }
        std::ifstream in(e.path(), std::ios::binary);
        std::stringstream buf;
        buf << in.rdbuf();
        in.close();
        std::string text = buf.str();
        size_t pos = 0;
        bool changed = false;
        while ((pos = text.find(from, pos)) != std::string::npos) {
            text.replace(pos, from.size(), to);
            pos += to.size();
            changed = true;
        }
        if (changed) {
            std::ofstream(e.path(), std::ios::binary) << text;
        }
    }
}

} // namespace

int main(int argc, char **argv)
{
    if (argc != 2) {
        std::cerr << "usage: golden_gen <output dir, e.g. rust/goldens>\n";
        return 2;
    }
    const fs::path out_dir = argv[1];

    // The default index root is $HOME. Use a fixed one so the output doesn't
    // depend on (or leak) the machine's home directory; it's written to the
    // goldens as the placeholder ${HOME}.
    const auto fake_home = fs::temp_directory_path() / "khala-golden-home";
    fs::create_directories(fake_home);
    setenv("HOME", fake_home.c_str(), 1);

    generate_fuzzy(out_dir);
    generate_config(out_dir);
    generate_transcripts(out_dir);

    replace_in_files(out_dir / "config", fs::canonical(fake_home).string(),
                     "${HOME}");
    fs::remove_all(fake_home);
    return 0;
}
