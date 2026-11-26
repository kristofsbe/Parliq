// os_signpost shim for parliq_macos::signpost (10 §2.4). The os_signpost macros need
// literal names and format strings (they land in __TEXT,__oslogstring), so every name is
// one case of a switch. Order must match parliq_platform::signpost::Name (append only);
// a test in signpost.rs checks it.
#include <os/log.h>
#include <os/signpost.h>
#include <stdint.h>

#define PQ_NAMES(X)                     \
    X(0, "take.total")                  \
    X(1, "hud.first_frame")             \
    X(2, "capture.sample_ready")        \
    X(3, "capture.ready_cue")           \
    X(4, "take.fence_wait")             \
    X(5, "engine.load")                 \
    X(6, "engine.mel")                  \
    X(7, "engine.ane_chunk")            \
    X(8, "engine.ane_terminal")         \
    X(9, "engine.decode")               \
    X(10, "engine.vocab_rescore")       \
    X(11, "clean.pipeline")             \
    X(12, "deliver.paste")              \
    X(13, "deliver.target_observed")    \
    X(14, "take.spool_seal_ack")        \
    X(15, "take.key_down")              \
    X(16, "take.key_up")                \
    X(17, "take.fence_ready")           \
    X(18, "engine.finalize")            \
    X(19, "take.transcript")            \
    X(20, "deliver.post")               \
    X(21, "deliver.observed")           \
    X(22, "disk.store_commit")          \
    X(23, "disk.spool_sync")            \
    X(24, "disk.spool_seal")

#define PQ_FMT "t_ns=%{public}llu v=%{public}lld"

void *pq_signpost_log(const char *subsystem) {
    return (void *)os_log_create(subsystem, "pipeline");
}

void pq_signpost_emit(void *handle, uint8_t kind, uint8_t name, uint64_t id, uint64_t t_ns,
                      int64_t value) {
    os_log_t log = (os_log_t)handle;
    if (!os_signpost_enabled(log)) {
        return;
    }
    os_signpost_id_t sid = (os_signpost_id_t)id;
    unsigned long long t = (unsigned long long)t_ns;
    long long v = (long long)value;
#define PQ_CASE(i, s)                                                   \
    case i:                                                             \
        if (kind == 0) {                                                \
            os_signpost_interval_begin(log, sid, s, PQ_FMT, t, v);      \
        } else if (kind == 1) {                                         \
            os_signpost_interval_end(log, sid, s, PQ_FMT, t, v);        \
        } else {                                                        \
            os_signpost_event_emit(log, sid, s, PQ_FMT, t, v);          \
        }                                                               \
        break;
    switch (name) {
        PQ_NAMES(PQ_CASE)
    default:
        break;
    }
#undef PQ_CASE
}

const char *pq_signpost_name(uint8_t name) {
#define PQ_STR(i, s) \
    case i:          \
        return s;
    switch (name) {
        PQ_NAMES(PQ_STR)
    default:
        return "";
    }
#undef PQ_STR
}
