// 首页 on a phone (crates/mobile-ffi/src/home.rs): signing in with an account, the computers of that
// account, and pairing with others. A computer from here is connected to with uulan_net_connect, at
// its "addr". Strings are UTF-8; what these functions return is freed with uulan_free_string.
// "Blocks": call it from a thread that may wait.
#ifndef FASTREMOTE_MOBILE_H
#define FASTREMOTE_MOBILE_H

#include <stdbool.h>
#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

/// Sends `body` (JSON; never to be logged) to `address` with POST, waits, and hands the answer to
/// fastremote_http_answer(reply, …) before it returns.
typedef void (*fastremote_http_cb)(const char *address, const char *body, void *reply);
/// `status` 0: there was no answer, `text` says why.
void fastremote_http_answer(void *reply, uint16_t status, const char *text);

/// Once, after uulan_mobile_init. `dir`: a folder of its own for the login and this device's key,
/// which must not go into a backup: they are this device's.
void fastremote_init(const char *dir, const char *device_name, fastremote_http_cb http);

/// Whether this build can connect by a 设备码 (外网直连).
bool fastremote_codes(void);

/// {unavailable: why this build has none of this, or null, account: {label, provider} or null, node:
/// this device's name, online, running, failed, status: the gateway's in words, devices: [{node, addr,
/// name ("": none), paired, mate: of the account, new_key: it has another key than before, saved: its
/// entry in `hosts` or null}], paired: [{node, name}]}. `hosts`: the config's "hosts".
char *fastremote_home(const char *hosts);

/// Signs in with a Microsoft account. Blocks until the browser has come back; `open` is called once,
/// with the address to show in it. NULL: signed in; "": given up; else why not.
char *fastremote_sign_in(void *ctx, void (*open)(void *ctx, const char *address));
void fastremote_sign_in_cancel(void);
/// Blocks. NULL, or why not (still signed in then).
char *fastremote_sign_out(void);
/// Asks the login site which computers the account has. Blocks. NULL, or why not.
char *fastremote_refresh(void);

/// Logs in to the gateway now, if signed in, and waits for it up to `wait_ms`: the first connection is
/// quicker then. Blocks a moment also with 0.
void fastremote_warm_up(uint32_t wait_ms);
/// The app is about to be suspended: logs out. Sessions break off, and can be taken up again. Blocks.
void fastremote_rest(void);
/// The app was suspended, and is back.
void fastremote_woke(void);

/// A device name that was typed: {node, addr} or {error}.
char *fastremote_node(const char *typed);
/// `node`'s other key is all right, the person says. NULL, or why it was not kept.
char *fastremote_trust_new_key(const char *node);
char *fastremote_unpair(const char *node);
/// Whether fastremote_pair has to come before connecting to `node`.
bool fastremote_needs_pairing(const char *node);

enum {
    FASTREMOTE_PAIR_CALLING = 0,
    FASTREMOTE_PAIR_TYPE_CODE = 1,  // the other computer shows a code; wrong: how often it was
    FASTREMOTE_PAIR_WAITING = 2,    // the person there has to allow it
};
/// Pairs with a computer. Blocks; `on_step` comes from the calling thread. NULL: paired; else why not.
char *fastremote_pair(const char *node, void *ctx, void (*on_step)(void *ctx, uint32_t step, uint32_t wrong));
void fastremote_pair_code(const char *code);
void fastremote_pair_cancel(void);

#ifdef __cplusplus
}
#endif

#endif
