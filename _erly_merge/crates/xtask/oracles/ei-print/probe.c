/*
 * probe.c -- C side of the erly-ei-print differential oracle.
 *
 * Drives the REAL ei_print_term from the pinned OTP's libei -- the
 * exact function erl_call uses to print an RPC RESULT term, via
 * ei_print_term(stdout, reply.buff, &i) at erl_call.c's reply path.
 *
 * Reads `<description>\t<etf_hex>` from stdin, one pair per line. The
 * `etf_hex` is the version-LESS ETF encoding of one term (exactly the
 * shape ei_print_term consumes: erl_call advances its index past the
 * 131 version byte with ei_decode_version before calling
 * ei_print_term, so the buffer the printer sees starts at the term
 * tag). For each line:
 *
 *   1. Decode the hex into a raw byte buffer.
 *   2. Run ei_s_print_term(&s, buf, &index) -- the in-memory sibling
 *      of ei_print_term, which writes the IDENTICAL text into a
 *      malloc'd string instead of a FILE* (same print_term core).
 *   3. On success (res >= 0), emit:   <description>\t<text>
 *      On failure (res < 0), emit:    <description>\tERR
 *
 * The description is echoed verbatim so the Rust side can pair output
 * lines with inputs without relying on ordering. Because ei_print_term
 * output can in principle contain a tab, the text is the REST of the
 * line after the first tab; the Rust side splits on the first tab only.
 *
 * Generated / compiled by `cargo xtask gen-ei-print-oracle`, which
 * resolves the include / lib paths from the mise-pinned OTP. See
 * ADR 0008 for the oracle discipline.
 */

#include <stdio.h>
#include <string.h>
#include <stdlib.h>

#include "ei.h"

/* Maximum stdin line length. Oracle ETF hex buffers are short. */
#define LINE_MAX 65536

static int hexval(char c) {
    if (c >= '0' && c <= '9') return c - '0';
    if (c >= 'a' && c <= 'f') return c - 'a' + 10;
    if (c >= 'A' && c <= 'F') return c - 'A' + 10;
    return -1;
}

int main(void) {
    char line[LINE_MAX];

    while (fgets(line, sizeof(line), stdin) != NULL) {
        /* strip trailing newline / carriage return */
        size_t len = strlen(line);
        while (len > 0 && (line[len - 1] == '\n' || line[len - 1] == '\r')) {
            line[--len] = '\0';
        }
        if (len == 0) {
            continue;
        }

        char *tab = strchr(line, '\t');
        if (tab == NULL) {
            /* malformed input line; skip */
            continue;
        }
        *tab = '\0';
        const char *desc = line;
        const char *hex = tab + 1;

        size_t hexlen = strlen(hex);
        if (hexlen % 2 != 0) {
            fprintf(stderr, "odd hex length for %s\n", desc);
            return 1;
        }
        size_t buflen = hexlen / 2;
        char *buf = malloc(buflen == 0 ? 1 : buflen);
        if (buf == NULL) {
            fprintf(stderr, "malloc failed\n");
            return 1;
        }
        int bad = 0;
        for (size_t i = 0; i < buflen; i++) {
            int hi = hexval(hex[2 * i]);
            int lo = hexval(hex[2 * i + 1]);
            if (hi < 0 || lo < 0) { bad = 1; break; }
            buf[i] = (char) ((hi << 4) | lo);
        }
        if (bad) {
            fprintf(stderr, "bad hex digit for %s\n", desc);
            free(buf);
            return 1;
        }

        char *s = NULL;
        int index = 0;
        int res = ei_s_print_term(&s, buf, &index);

        fputs(desc, stdout);
        fputc('\t', stdout);
        if (res < 0) {
            fputs("ERR", stdout);
        } else if (s != NULL) {
            fputs(s, stdout);
        }
        fputc('\n', stdout);

        free(s);
        free(buf);
    }

    return 0;
}
