// The way to libtorrent: requests and answers are bencoded dictionaries, so
// that one function is enough. Nothing in here decides anything; that's what
// src/torrent does.

#include <libtorrent/add_torrent_params.hpp>
#include <libtorrent/alert_types.hpp>
#include <libtorrent/announce_entry.hpp>
#include <libtorrent/bdecode.hpp>
#include <libtorrent/bencode.hpp>
#include <libtorrent/load_torrent.hpp>
#include <libtorrent/magnet_uri.hpp>
#include <libtorrent/peer_info.hpp>
#include <libtorrent/pread_disk_io.hpp>
#include <libtorrent/read_resume_data.hpp>
#include <libtorrent/session.hpp>
#include <libtorrent/session_params.hpp>
#include <libtorrent/torrent_handle.hpp>
#include <libtorrent/torrent_info.hpp>
#include <libtorrent/torrent_status.hpp>
#include <libtorrent/write_resume_data.hpp>

#include <cstdlib>
#include <cstring>
#include <map>
#include <mutex>
#include <set>
#include <sstream>

using lt::bdecode_node;
using lt::entry;
using Dict = entry::dictionary_type;
using List = entry::list_type;
using lt::span;
using lt::string_view;
namespace tf = lt::torrent_flags;

namespace {

struct Session {
    lt::session ses;
    std::mutex lock;
    /// Held while news is read: fetching some frees what was fetched before.
    std::mutex reading;
    std::map<std::int64_t, lt::torrent_handle> all;
    /// Complete ones that were asked to write everything out, and whether they have.
    std::map<std::int64_t, bool> flushed;
    explicit Session(lt::session_params p) : ses(std::move(p)) {}
};

string_view str(bdecode_node const& d, char const* k) { return d.dict_find_string_value(k); }
std::int64_t num(bdecode_node const& d, char const* k, std::int64_t or_else = 0) { return d.dict_find_int_value(k, or_else); }
bool has(bdecode_node const& d, char const* k) { return bool(d.dict_find(k)); }
span<char const> bytes(string_view s) { return {s.data(), int(s.size())}; }

/// Folders are told apart by / in Demuse, on Windows too.
std::string slashes(std::string p, char from, char to) {
#ifdef _WIN32
    for (auto& c : p) if (c == from) c = to;
#else
    (void)from, (void)to;
#endif
    return p;
}
std::string path_out(std::string p) { return slashes(std::move(p), '\\', '/'); }
std::string path_in(string_view p) { return slashes(std::string(p), '/', '\\'); }

std::string hex(char const* p, std::size_t n) {
    static char const* const d = "0123456789abcdef";
    std::string s;
    for (std::size_t i = 0; i < n; ++i) {
        s += d[(unsigned char)(p[i]) >> 4];
        s += d[(unsigned char)(p[i]) & 15];
    }
    return s;
}

void hashes(Dict& out, lt::info_hash_t const& h) {
    if (h.has_v1()) out["v1"] = hex(h.v1.data(), h.v1.size());
    if (h.has_v2()) out["v2"] = hex(h.v2.data(), h.v2.size());
}

/// What a torrent has in it.
Dict about(lt::add_torrent_params const& p) {
    Dict out;
    hashes(out, p.info_hashes);
    out["name"] = p.name;
    out["magnet"] = lt::make_magnet_uri(p);
    List tr;
    for (auto const& t : p.trackers) tr.emplace_back(t);
    out["trackers"] = tr;
    out["comment"] = p.comment;
    if (!p.ti) return out;
    auto const& ti = *p.ti;
    out["name"] = ti.name();
    out["private"] = ti.priv() ? 1 : 0;
    out["piece"] = ti.piece_length();
    out["pieces"] = ti.num_pieces();
    // Whether everything is in a folder of the torrent's name.
    auto const& fs = ti.layout();
    out["folder"] = (fs.num_files() > 1 || path_out(fs.file_path(lt::file_index_t{0})).find('/') != std::string::npos) ? 1 : 0;
    List files;
    for (auto const i : fs.file_range()) {
        Dict f;
        f["path"] = path_out(fs.file_path(i));
        f["size"] = fs.file_size(i);
        f["first"] = std::int64_t(fs.file_offset(i));
        if (fs.pad_file_at(i)) f["pad"] = 1;
        files.emplace_back(f);
    }
    out["files"] = files;
    return out;
}

std::vector<lt::download_priority_t> priorities(string_view s) {
    std::vector<lt::download_priority_t> v;
    for (char c : s) v.emplace_back(std::uint8_t(c - '0'));
    return v;
}

void apply(lt::settings_pack& s, bdecode_node const& d) {
    using sp = lt::settings_pack;
    for (int i = 0; i < d.dict_size(); ++i) {
        auto const kv = d.dict_at(i);
        std::string const k(kv.first);
        int const id = lt::setting_by_name(k);
        if (id < 0) continue;
        switch (id & sp::type_mask) {
            case sp::string_type_base: s.set_str(id, std::string(kv.second.string_value())); break;
            case sp::int_type_base: s.set_int(id, int(kv.second.int_value())); break;
            case sp::bool_type_base: s.set_bool(id, kv.second.int_value() != 0); break;
        }
    }
}

lt::settings_pack settings(bdecode_node const& d) {
    using sp = lt::settings_pack;
    lt::settings_pack s;
    s.set_int(sp::alert_mask, lt::alert_category::error | lt::alert_category::status | lt::alert_category::storage);
    s.set_int(sp::alert_queue_size, 100000);
    // Which torrents run is decided outside.
    for (int k : {int(sp::active_downloads), int(sp::active_seeds), int(sp::active_limit), int(sp::active_tracker_limit), int(sp::active_dht_limit), int(sp::active_lsd_limit)}) s.set_int(k, -1);
    s.set_int(sp::stop_tracker_timeout, 2);
    s.set_bool(sp::rate_limit_ip_overhead, false);
    s.set_str(sp::dht_bootstrap_nodes, "dht.libtorrent.org:25401,dht.transmissionbt.com:6881,router.bittorrent.com:6881,router.utorrent.com:6881");
    apply(s, d);
    return s;
}

lt::torrent_handle find(Session& s, bdecode_node const& d) {
    std::lock_guard<std::mutex> g(s.lock);
    auto const i = s.all.find(num(d, "id"));
    if (i == s.all.end() || !i->second.is_valid()) throw std::runtime_error("no such torrent");
    return i->second;
}

std::int64_t id_of(Session& s, lt::torrent_handle const& h) {
    std::lock_guard<std::mutex> g(s.lock);
    for (auto const& a : s.all)
        if (a.second == h) return a.first;
    return -1;
}

std::string bencoded(entry const& e) {
    std::string s;
    lt::bencode(std::back_inserter(s), e);
    return s;
}

Dict add(Session& s, bdecode_node const& d) {
    lt::add_torrent_params p;
    lt::error_code ec;
    if (has(d, "resume")) {
        p = lt::read_resume_data(bytes(str(d, "resume")), ec);
        if (ec) p = {};
    }
    if (has(d, "torrent") && !p.ti) {
        auto t = lt::load_torrent_buffer(bytes(str(d, "torrent")));
        if (p.info_hashes == lt::info_hash_t{}) p = std::move(t);
        else p.ti = t.ti;
    } else if (has(d, "magnet") && p.info_hashes == lt::info_hash_t{}) {
        p = lt::parse_magnet_uri(str(d, "magnet"));
    }
    if (has(d, "magnet") && p.ti) {
        // It may name others who have it.
        auto const m = lt::parse_magnet_uri(str(d, "magnet"), ec);
        if (!ec) p.peers.insert(p.peers.end(), m.peers.begin(), m.peers.end());
    }
    p.save_path = path_in(str(d, "dir"));
    p.part_file_dir = path_in(str(d, "parts"));
    p.storage_mode = lt::storage_mode_sparse;
    if (has(d, "prio")) {
        p.file_priorities = priorities(str(d, "prio"));
        p.piece_priorities.clear();
    }
    if (auto const names = d.dict_find_list("names"))
        for (int i = 0; i < names.list_size(); ++i) {
            auto const n = names.list_at(i);
            p.renamed_files[lt::file_index_t(int(n.list_int_value_at(0)))] = path_in(n.list_string_value_at(1));
        }
    if (auto const more = d.dict_find_list("trackers")) {
        std::set<std::string> have(p.trackers.begin(), p.trackers.end());
        int tier = 0;
        for (int t : p.tracker_tiers) tier = std::max(tier, t + 1);
        p.tracker_tiers.resize(p.trackers.size(), 0);
        for (int i = 0; i < more.list_size(); ++i) {
            std::string const u(more.list_string_value_at(i));
            if (!have.insert(u).second) continue;
            p.trackers.push_back(u);
            p.tracker_tiers.push_back(tier);
        }
    }
    if (auto const peers = d.dict_find_list("peers"))
        for (int i = 0; i < peers.list_size(); ++i) {
            auto const n = peers.list_at(i);
            auto const a = lt::make_address(std::string(n.list_string_value_at(0)), ec);
            if (!ec) p.peers.emplace_back(a, std::uint16_t(n.list_int_value_at(1)));
        }
    if (has(d, "conns")) p.max_connections = int(num(d, "conns"));
    auto const set = [&](lt::torrent_flags_t f, bool on) { if (on) p.flags |= f; else p.flags &= ~f; };
    set(tf::auto_managed, false);
    set(tf::duplicate_is_error, true);
    set(tf::paused, num(d, "paused") != 0);
    set(tf::sequential_download, num(d, "sequential") != 0);
    set(tf::stop_when_ready, num(d, "check") != 0);
    set(tf::upload_mode, num(d, "share") != 0);
    set(tf::default_dont_download, num(d, "look") != 0);
    set(tf::override_trackers, false);
    set(tf::disable_pex, num(d, "nopex") != 0);
    auto const h = s.ses.add_torrent(std::move(p));
    {
        std::lock_guard<std::mutex> g(s.lock);
        s.all[num(d, "id")] = h;
        s.flushed.erase(num(d, "id"));
    }
    Dict out;
    hashes(out, h.info_hashes());
    return out;
}

/// Whether a piece, or every complete one, is really in its files. libtorrent
/// calls a piece its own as soon as the sum is right, which is a little earlier.
/// Of a torrent that has everything it no longer tells: see `flushed`.
bool written(lt::torrent_handle const& h, int piece) {
    for (auto const& p : h.get_download_queue()) {
        if (piece >= 0 ? static_cast<int>(p.piece_index) == piece : p.finished + p.writing >= p.blocks_in_piece) return false;
    }
    return true;
}

/// Whether all of a complete torrent is in its files. Asks for it the first time.
bool flushed(Session& s, std::int64_t id, lt::torrent_handle const& h) {
    {
        std::lock_guard<std::mutex> g(s.lock);
        auto const at = s.flushed.emplace(id, false);
        if (!at.second) return at.first->second;
    }
    h.flush_cache();
    return false;
}

Dict status(Session& s) {
    using th = lt::torrent_handle;
    List list;
    auto const all = s.ses.get_torrent_status([](lt::torrent_status const&) { return true; }, th::query_distributed_copies | th::query_accurate_download_counters | th::query_last_seen_complete);
    auto const now = lt::clock_type::now();
    for (auto const& t : all) {
        auto const id = id_of(s, t.handle);
        if (id < 0) continue;
        Dict o;
        o["id"] = id;
        o["state"] = int(t.state);
        o["paused"] = (t.flags & tf::paused) ? 1 : 0;
        o["progress"] = t.progress_ppm;
        o["total"] = t.total;
        o["wanted"] = t.total_wanted;
        o["done"] = t.total_wanted_done;
        o["down"] = t.download_payload_rate;
        o["up"] = t.upload_payload_rate;
        o["got"] = t.all_time_download;
        o["given"] = t.all_time_upload;
        // Those two only move once a second, which is no good for a speed.
        // These count all along, but only for as long as the torrent is here.
        o["came"] = t.total_payload_download;
        o["went"] = t.total_payload_upload;
        o["wasted"] = t.total_failed_bytes + t.total_redundant_bytes;
        o["peers"] = t.num_peers;
        o["seeds"] = t.num_seeds;
        o["known_peers"] = std::max(t.list_peers, t.num_complete + t.num_incomplete);
        o["known_seeds"] = std::max(t.list_seeds, t.num_complete);
        o["copies"] = std::int64_t(t.distributed_full_copies) * 1000 + t.distributed_fraction;
        o["seen"] = std::int64_t(t.last_seen_complete);
        o["finished"] = t.is_finished ? 1 : 0;
        if (!t.is_finished) {
            std::lock_guard<std::mutex> g(s.lock);
            s.flushed.erase(id);
        } else if (!(t.flags & tf::upload_mode)) o["written"] = flushed(s, id, t.handle) && written(t.handle, -1) ? 1 : 0;
        o["meta"] = t.has_metadata ? 1 : 0;
        o["unsaved"] = t.need_save_resume_data ? 1 : 0;
        o["shared_for"] = std::int64_t(lt::total_seconds(t.seeding_duration));
        o["idle"] = t.last_download.time_since_epoch().count() == 0 ? std::int64_t(-1) : std::int64_t(lt::total_seconds(now - t.last_download));
        if (t.errc) {
            o["error"] = t.errc.message();
            o["code"] = t.errc.category() == boost::system::system_category() || t.errc.category() == boost::system::generic_category() ? t.errc.value() : 0;
        }
        list.emplace_back(o);
    }
    Dict out;
    out["torrents"] = list;
    out["port"] = s.ses.listen_port();
    out["dht"] = s.ses.is_dht_running() ? 1 : 0;
    return out;
}

void peer_list(Dict& out, lt::torrent_handle const& h) {
    std::vector<lt::peer_info> all;
    h.get_peer_info(all);
    using pi = lt::peer_info;
    List l;
    for (auto const& p : all) {
        Dict o;
        auto const at = p.remote_endpoint();
        o["ip"] = at.address().to_string();
        o["port"] = at.port();
        o["client"] = p.client;
        o["down"] = p.payload_down_speed;
        o["up"] = p.payload_up_speed;
        o["got"] = p.total_download;
        o["given"] = p.total_upload;
        o["progress"] = p.progress_ppm;
        o["seed"] = (p.flags & pi::seed) ? 1 : 0;
        o["connecting"] = (p.flags & (pi::connecting | pi::handshake)) ? 1 : 0;
        o["utp"] = (p.flags & pi::utp_socket) ? 1 : 0;
        o["encrypted"] = (p.flags & (pi::rc4_encrypted | pi::plaintext_encrypted | pi::ssl_socket)) ? 1 : 0;
        o["web"] = (p.connection_type & (pi::web_seed | pi::http_seed)) ? 1 : 0;
        l.emplace_back(o);
    }
    out["peers"] = l;
}

void tracker_list(Dict& out, lt::torrent_handle const& h) {
    List l;
    auto const now = lt::clock_type::now();
    for (auto const& t : h.trackers()) {
        Dict o;
        o["url"] = t.url;
        o["tier"] = int(t.tier);
        bool updating = false, ok = false, tried = false;
        std::string error;
        int seeds = -1, peers = -1;
        std::int64_t next = -1;
        for (auto const& e : t.endpoints)
            for (auto const& a : e.info_hashes) {
                updating |= a.updating;
                if (a.fails == 0 && a.start_sent) ok = true;
                if (a.fails > 0) {
                    tried = true;
                    // The word of the tracker itself says most.
                    error = !a.message.empty() ? a.message : a.last_error.message();
                }
                seeds = std::max(seeds, a.scrape_complete);
                peers = std::max(peers, a.scrape_incomplete);
                auto const in = lt::total_seconds(a.next_announce - lt::time_point_cast<lt::seconds32>(now));
                if (in > 0 && (next < 0 || in < next)) next = in;
            }
        o["state"] = updating ? "updating" : ok ? "ok" : tried ? "error" : "waiting";
        if (!ok && tried) o["error"] = error;
        o["seeds"] = seeds;
        o["peers"] = peers;
        o["next"] = next;
        l.emplace_back(o);
    }
    out["trackers"] = l;
}

void piece_map(Dict& out, lt::torrent_handle const& h) {
    auto const st = h.status(lt::torrent_handle::query_pieces);
    std::string map(std::size_t(st.pieces.size()), '0');
    if (st.pieces.empty() && st.is_seeding) {
        if (auto const ti = h.torrent_file()) map.assign(std::size_t(ti->num_pieces()), '2');
    }
    for (int i = 0; i < st.pieces.size(); ++i)
        if (st.pieces[lt::piece_index_t(i)]) map[std::size_t(i)] = '2';
    for (auto const& q : h.get_download_queue()) {
        auto const i = std::size_t(static_cast<int>(q.piece_index));
        if (i < map.size() && map[i] == '0') map[i] = '1';
    }
    out["map"] = map;
}

/// What has happened since the last time.
List news(Session& s) {
    std::lock_guard<std::mutex> only(s.reading);
    std::vector<lt::alert*> all;
    s.ses.pop_alerts(&all);
    List out;
    for (auto const* a : all) {
        Dict o;
        auto const put = [&](char const* what, lt::torrent_handle const& h) {
            o["what"] = what;
            o["id"] = id_of(s, h);
            out.emplace_back(o);
        };
        if (auto const* x = lt::alert_cast<lt::save_resume_data_alert>(a)) {
            o["resume"] = bencoded(lt::write_resume_data(x->params));
            put("resume", x->handle);
        } else if (auto const* x = lt::alert_cast<lt::save_resume_data_failed_alert>(a)) {
            put("unsaved", x->handle);
        } else if (auto const* x = lt::alert_cast<lt::metadata_received_alert>(a)) {
            put("meta", x->handle);
        } else if (auto const* x = lt::alert_cast<lt::metadata_failed_alert>(a)) {
            o["error"] = x->error.message();
            put("badmeta", x->handle);
        } else if (auto const* x = lt::alert_cast<lt::torrent_finished_alert>(a)) {
            put("finished", x->handle);
        } else if (auto const* x = lt::alert_cast<lt::cache_flushed_alert>(a)) {
            auto const id = id_of(s, x->handle);
            std::lock_guard<std::mutex> g(s.lock);
            auto const at = s.flushed.find(id);
            if (at != s.flushed.end()) at->second = true;
        } else if (auto const* x = lt::alert_cast<lt::torrent_checked_alert>(a)) {
            put("checked", x->handle);
        } else if (auto const* x = lt::alert_cast<lt::file_error_alert>(a)) {
            o["error"] = x->error.message();
            put("disk", x->handle);
        } else if (auto const* x = lt::alert_cast<lt::listen_failed_alert>(a)) {
            o["error"] = x->error.message();
            o["what"] = "deaf";
            out.emplace_back(o);
        }
    }
    return out;
}

/// Leaves top priority to the pieces from `a` up to `b`. Those are picked before
/// all others but in any order, so there may only be a few of them.
void only_top(lt::torrent_handle const& h, int a, int b) {
    auto const now = h.get_piece_priorities();
    std::vector<std::pair<lt::piece_index_t, lt::download_priority_t>> change;
    for (int i = 0; i < int(now.size()); ++i) {
        bool const in = i >= a && i < b;
        bool const top = now[std::size_t(i)] == lt::top_priority;
        // What nobody wants stays out.
        if (in != top && now[std::size_t(i)] != lt::dont_download) change.emplace_back(lt::piece_index_t(i), in ? lt::top_priority : lt::download_priority_t(6));
    }
    if (!change.empty()) h.prioritize_pieces(change);
}

/// Plays a file: players look at its end before they begin, and the rest is
/// fetched in order.
void play(lt::torrent_handle const& h, bdecode_node const& d) {
    auto const ti = h.torrent_file();
    if (!ti) return;
    auto const& fs = ti->layout();
    lt::file_index_t const f(int(num(d, "file")));
    if (f >= fs.end_file() || fs.file_size(f) == 0) return;
    int const a = static_cast<int>(fs.map_file(f, 0, 1).piece), z = static_cast<int>(fs.map_file(f, fs.file_size(f) - 1, 1).piece);
    int const tail = std::max(1, int((1 << 20) / ti->piece_length()));
    only_top(h, std::max(a, z + 1 - tail), z + 1);
    h.set_flags(tf::sequential_download);
    h.set_sequential_range(lt::piece_index_t(a), lt::piece_index_t(z));
}

entry call(Session* s, bdecode_node const& d) {
    std::string const what(str(d, "do"));
    if (what == "read") {
        lt::load_torrent_limits big;
        big.max_buffer_size = 64 << 20;
        auto const p = lt::load_torrent_buffer(bytes(str(d, "torrent")), big);
        return about(p);
    }
    if (what == "magnet") return about(lt::parse_magnet_uri(str(d, "link")));
    if (s == nullptr) throw std::runtime_error("not running");
    if (what == "wait") {
        s->ses.wait_for_alert(lt::milliseconds(int(num(d, "ms"))));
        Dict o;
        o["news"] = news(*s);
        return o;
    }
    if (what == "add") return add(*s, d);
    if (what == "status") return status(*s);
    if (what == "settings") {
        lt::settings_pack p;
        apply(p, d.dict_find_dict("set"));
        s->ses.apply_settings(p);
        return Dict{};
    }
    if (what == "state") {
        Dict o;
        auto const b = lt::write_session_params_buf(s->ses.session_state(lt::session::save_dht_state), lt::session::save_dht_state);
        o["state"] = std::string(b.begin(), b.end());
        return o;
    }
    auto const h = find(*s, d);
    if (what == "pause") h.pause();
    else if (what == "resume") {
        h.clear_error();
        h.unset_flags(tf::stop_when_ready | tf::upload_mode);
        h.resume();
    } else if (what == "recheck") {
        if (num(d, "stop")) h.set_flags(tf::stop_when_ready);
        h.force_recheck();
        h.resume();
    } else if (what == "announce") {
        h.force_reannounce(0, -1, lt::torrent_handle::ignore_min_interval);
        h.force_dht_announce();
    } else if (what == "dht") h.force_dht_announce();
    else if (what == "sequential") h.set_flags(num(d, "on") ? tf::sequential_download : lt::torrent_flags_t{}, tf::sequential_download);
    else if (what == "prio") h.prioritize_files(priorities(str(d, "prio")));
    else if (what == "play") play(h, d);
    else if (what == "need") {
        // Someone waits for these, the first one most.
        if (num(d, "clear")) h.clear_piece_deadlines();
        int const a = int(num(d, "from")), n = int(num(d, "n"));
        if (n > 0) {
            only_top(h, a, a + n);
            for (int i = 0; i < n; ++i) h.set_piece_deadline(lt::piece_index_t(a + i), 150 * i);
            // From there on in order, and what's before it at last.
            h.set_sequential_range(lt::piece_index_t(a), lt::piece_index_t(std::max(a, int(num(d, "last")))));
        }
    } else if (what == "have") {
        Dict o;
        int const p = int(num(d, "piece"));
        o["have"] = h.have_piece(lt::piece_index_t(p)) && written(h, p) && (!h.status({}).is_seeding || flushed(*s, num(d, "id"), h)) ? 1 : 0;
        return o;
    } else if (what == "track") {
        std::set<std::string> have;
        int tier = 0;
        for (auto const& t : h.trackers()) {
            have.insert(t.url);
            tier = std::max(tier, int(t.tier) + 1);
        }
        auto const l = d.dict_find_list("trackers");
        for (int i = 0; i < l.list_size(); ++i) {
            lt::announce_entry e{l.list_string_value_at(i)};
            e.tier = std::uint8_t(std::min(tier, 255));
            if (have.insert(e.url).second) h.add_tracker(e);
        }
    } else if (what == "untrack") {
        std::vector<lt::announce_entry> keep;
        for (auto const& t : h.trackers())
            if (t.url != str(d, "url")) keep.push_back(t);
        h.replace_trackers(keep);
    } else if (what == "pex") h.set_flags(num(d, "on") ? lt::torrent_flags_t{} : tf::disable_pex, tf::disable_pex);
    else if (what == "remove") {
        s->ses.remove_torrent(h, lt::session::delete_partfile);
        std::lock_guard<std::mutex> g(s->lock);
        s->all.erase(num(d, "id"));
        s->flushed.erase(num(d, "id"));
    } else if (what == "save") h.save_resume_data(lt::torrent_handle::save_info_dict | lt::torrent_handle::flush_disk_cache);
    else if (what == "detail") {
        Dict o;
        std::string const part(str(d, "part"));
        if (part == "peers") peer_list(o, h);
        else if (part == "trackers") tracker_list(o, h);
        else if (part == "pieces") piece_map(o, h);
        else if (part == "files") {
            List l;
            for (auto const n : h.file_progress()) l.emplace_back(n);
            o["files"] = l;
        } else if (part == "meta") {
            if (auto const ti = h.torrent_file()) {
                auto p = h.get_resume_data(lt::torrent_handle::save_info_dict);
                p.ti = std::const_pointer_cast<lt::torrent_info>(ti);
                o["torrent"] = bencoded(lt::write_torrent_file(p, lt::write_flags::allow_missing_piece_layer));
                List l;
                for (auto const& e : p.peers) {
                    Dict x;
                    x["ip"] = e.address().to_string();
                    x["port"] = e.port();
                    l.emplace_back(x);
                }
                o["peers"] = l;
            }
        }
        return o;
    } else throw std::runtime_error("unknown request: " + what);
    return Dict{};
}

char* answer(entry const& e, std::size_t* len) {
    std::string const s = bencoded(e);
    *len = s.size();
    char* p = static_cast<char*>(std::malloc(s.size() + 1));
    if (p) std::memcpy(p, s.data(), s.size());
    else *len = 0;
    return p;
}

char* fail(char const* why, std::size_t* len) {
    Dict o;
    o["failed"] = std::string(why);
    return answer(o, len);
}

bdecode_node parse(char const* in, std::size_t n) {
    lt::error_code ec;
    auto const d = lt::bdecode({in, int(n)}, ec, nullptr, 100, 20000000);
    if (ec || d.type() != bdecode_node::dict_t) throw std::runtime_error("bad request");
    return d;
}

}  // namespace

extern "C" {

/// Starts a session. `state` is what "state" gave the last time.
void* demuse_torrent_open(char const* conf, std::size_t n, char const* state, std::size_t m) noexcept {
    try {
        auto const d = parse(conf, n);
        lt::session_params p;
        if (m > 0) {
            try {
                p = lt::read_session_params(span<char const>{state, int(m)}, lt::session::save_dht_state);
            } catch (std::exception const&) {
                p = {};
            }
        }
        p.settings = settings(d);
        p.disk_io_constructor = lt::pread_disk_io_constructor;
        auto* const s = new Session(std::move(p));
        // The speed limits are for everyone, computers next to us as well.
        lt::ip_filter all;
        std::uint32_t const usual = 1u << static_cast<std::uint32_t>(lt::session::global_peer_class_id);
        all.add_rule(lt::address_v4::any(), lt::address_v4::broadcast(), usual);
        all.add_rule(lt::address_v6::any(), lt::make_address_v6("ffff:ffff:ffff:ffff:ffff:ffff:ffff:ffff"), usual);
        s->ses.set_peer_class_filter(all);
        return s;
    } catch (...) {
        return nullptr;
    }
}

/// Answers a request. The answer is freed with `demuse_torrent_free`.
char* demuse_torrent_call(void* s, char const* in, std::size_t n, std::size_t* len) noexcept {
    try {
        try {
            return answer(call(static_cast<Session*>(s), parse(in, n)), len);
        } catch (std::exception const& e) {
            return fail(e.what(), len);
        }
    } catch (...) {
        *len = 0;
        return nullptr;
    }
}

void demuse_torrent_free(char* p) noexcept { std::free(p); }

/// Ends a session; tells the trackers, for a few seconds at most.
void demuse_torrent_close(void* s) noexcept {
    try {
        delete static_cast<Session*>(s);
    } catch (...) {
    }
}
}
