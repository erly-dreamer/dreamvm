/*
 * probe.c -- C side of the erly-ei-term differential oracle.
 *
 * Drives the REAL ei_x_format_wo_ver from the pinned OTP's libei -- the
 * exact function erl_call uses to parse its `-a 'Mod Fun Args'` Args.
 *
 * Reads `<description>\t<source_text>` from stdin, one pair per line.
 * For each line:
 *
 *   1. Run ei_x_format_wo_ver(&x, source) (no version prefix, exactly
 *      as erl_call does at erl_call.c's apply path).
 *   2. On success, emit:   <description>\t<hex_of_x.buff[0..x.index]>
 *      On failure (res<0), emit: <description>\tERR
 *
 * The description is echoed verbatim so the Rust side can pair output
 * lines with inputs without relying on ordering.
 *
 * This is generated/compiled by `cargo xtask gen-ei-term-oracle`, which
 * resolves the include / lib paths from the mise-pinned OTP. See
 * ADR 0008 for the oracle discipline.
 */

#include <stdio.h>
#include <string.h>
#include <stdlib.h>

#include "ei.h"

/* Maximum line length we accept from stdin. Oracle inputs are short. */
#define LINE_MAX 8192

static void emit_hex(const char *desc, const ei_x_buff *x) {
    fputs(desc, stdout);
    fputc('\t', stdout);
    for (int i = 0; i < x->index; i++) {
        printf("%02X", (unsigned char) x->buff[i]);
    }
    fputc('\n', stdout);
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
        const char *source = tab + 1;

        ei_x_buff x;
        if (ei_x_new(&x) != 0) {
            fprintf(stderr, "ei_x_new failed\n");
            return 1;
        }

        int res = ei_x_format_wo_ver(&x, source);
        if (res < 0) {
            fputs(desc, stdout);
            fputs("\tERR\n", stdout);
        } else {
            emit_hex(desc, &x);
        }

        ei_x_free(&x);
    }

    return 0;
}
