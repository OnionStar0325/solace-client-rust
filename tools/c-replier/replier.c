/* Temporary topic replier for request/reply tests.
 * usage: replier <host> <vpn> <user> <password> <topic-subscription> [delay_ms]
 * Replies to every request with {"reply":"OK","topic":...,"echo":...}. */
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <signal.h>
#include <unistd.h>
#include "solclient/solClient.h"
#include "solclient/solClientMsg.h"

static volatile int running = 1;
static int delay_ms = 0;
static unsigned long served = 0;

static void on_sig(int s) { (void)s; running = 0; }

/* Decode body: SDT stream fields first, else raw binary attachment. */
static void body_of(solClient_opaqueMsg_pt msg, char *out, size_t cap) {
    out[0] = 0;
    solClient_opaqueContainer_pt c = NULL;
    if (solClient_msg_getBinaryAttachmentStream(msg, &c) == SOLCLIENT_OK) {
        solClient_field_t f; const char *name;
        while (solClient_container_hasNextField(c)) {
            if (solClient_container_getNextField(c, &f, sizeof(f), &name) != SOLCLIENT_OK) break;
            size_t len = strlen(out);
            if (f.type == SOLCLIENT_BYTEARRAY) {
                size_t n = f.length < cap - len - 1 ? f.length : cap - len - 1;
                memcpy(out + len, f.value.bytearray, n); out[len + n] = 0;
            } else if (f.type == SOLCLIENT_STRING) {
                strncat(out, f.value.string, cap - len - 1);
            }
        }
        solClient_container_closeMapStream(&c);
        return;
    }
    void *p = NULL; solClient_uint32_t n = 0;
    if (solClient_msg_getBinaryAttachmentPtr(msg, &p, &n) == SOLCLIENT_OK) {
        if (n > cap - 1) n = cap - 1;
        memcpy(out, p, n); out[n] = 0;
    }
}

static void json_escape(const char *in, char *out, size_t cap) {
    size_t o = 0;
    for (; *in && o + 7 < cap; in++) {
        unsigned char ch = (unsigned char)*in;
        if (ch == '"' || ch == 92) { out[o++] = 92; out[o++] = ch; }
        else if (ch == '\n') { out[o++] = 92; out[o++] = 'n'; }
        else if (ch == '\r') { out[o++] = 92; out[o++] = 'r'; }
        else if (ch == '\t') { out[o++] = 92; out[o++] = 't'; }
        else if (ch < 0x20) { o += snprintf(out + o, cap - o, "%cu%04x", 92, ch); }
        else out[o++] = ch;
    }
    out[o] = 0;
}

static solClient_rxMsgCallback_returnCode_t on_msg(solClient_opaqueSession_pt s, solClient_opaqueMsg_pt msg, void *u) {
    (void)u;
    solClient_destination_t rt;
    if (solClient_msg_getReplyTo(msg, &rt, sizeof(rt)) != SOLCLIENT_OK) {
        fprintf(stderr, "message without reply-to ignored\n");
        return SOLCLIENT_CALLBACK_OK;
    }
    solClient_destination_t dest; const char *topic = "?";
    if (solClient_msg_getDestination(msg, &dest, sizeof(dest)) == SOLCLIENT_OK) topic = dest.dest;

    static char body[65536], esc[140000], reply[150000];
    body_of(msg, body, sizeof(body));
    json_escape(body, esc, sizeof(esc));
    snprintf(reply, sizeof(reply), "{\"reply\":\"OK\",\"replier\":\"oci-vm1\",\"topic\":\"%s\",\"echo\":\"%s\"}", topic, esc);

    if (delay_ms > 0) usleep(delay_ms * 1000);
    solClient_opaqueMsg_pt r = NULL;
    solClient_msg_alloc(&r);
    solClient_msg_setBinaryAttachment(r, reply, (solClient_uint32_t)strlen(reply));
    solClient_returnCode_t rc = solClient_session_sendReply(s, msg, r);
    solClient_msg_free(&r);
    served++;
    fprintf(stderr, "[%lu] %s -> reply rc=%d (%zu bytes)\n", served, topic, rc, strlen(reply));
    return SOLCLIENT_CALLBACK_OK;
}

static void on_event(solClient_opaqueSession_pt s, solClient_session_eventCallbackInfo_pt e, void *u) {
    (void)s; (void)u;
    fprintf(stderr, "session event: %s %s\n", solClient_session_eventToString(e->sessionEvent), e->info_p ? e->info_p : "");
}

int main(int argc, char **argv) {
    if (argc < 6) { fprintf(stderr, "usage: %s host vpn user password topic [delay_ms]\n", argv[0]); return 2; }
    if (argc > 6) delay_ms = atoi(argv[6]);
    signal(SIGINT, on_sig); signal(SIGTERM, on_sig);
    setvbuf(stderr, NULL, _IOLBF, 0);

    solClient_initialize(SOLCLIENT_LOG_WARNING, NULL);
    const char *cprops[] = { SOLCLIENT_CONTEXT_PROP_CREATE_THREAD, SOLCLIENT_PROP_ENABLE_VAL, NULL };
    solClient_opaqueContext_pt ctx = NULL;
    solClient_context_createFuncInfo_t cinfo = SOLCLIENT_CONTEXT_CREATEFUNC_INITIALIZER;
    if (solClient_context_create((char **)cprops, &ctx, &cinfo, sizeof(cinfo)) != SOLCLIENT_OK) return 1;

    const char *sprops[] = {
        SOLCLIENT_SESSION_PROP_HOST, argv[1], SOLCLIENT_SESSION_PROP_VPN_NAME, argv[2],
        SOLCLIENT_SESSION_PROP_USERNAME, argv[3], SOLCLIENT_SESSION_PROP_PASSWORD, argv[4],
        SOLCLIENT_SESSION_PROP_RECONNECT_RETRIES, "-1", NULL };
    solClient_session_createFuncInfo_t sinfo = SOLCLIENT_SESSION_CREATEFUNC_INITIALIZER;
    sinfo.rxMsgInfo.callback_p = on_msg;
    sinfo.eventInfo.callback_p = on_event;
    solClient_opaqueSession_pt session = NULL;
    if (solClient_session_create((char **)sprops, ctx, &session, &sinfo, sizeof(sinfo)) != SOLCLIENT_OK) return 1;
    if (solClient_session_connect(session) != SOLCLIENT_OK) {
        fprintf(stderr, "connect failed: %s\n", solClient_getLastErrorInfo()->errorStr); return 1;
    }
    if (solClient_session_topicSubscribeExt(session, SOLCLIENT_SUBSCRIBE_FLAGS_WAITFORCONFIRM, argv[5]) != SOLCLIENT_OK) {
        fprintf(stderr, "subscribe failed: %s\n", solClient_getLastErrorInfo()->errorStr); return 1;
    }
    fprintf(stderr, "replier ready on '%s' (delay %d ms)\n", argv[5], delay_ms);
    while (running) sleep(1);
    fprintf(stderr, "served %lu request(s); shutting down\n", served);
    solClient_session_disconnect(session);
    solClient_session_destroy(&session);
    solClient_context_destroy(&ctx);
    solClient_cleanup();
    return 0;
}
