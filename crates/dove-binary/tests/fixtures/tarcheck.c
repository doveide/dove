/* A tiny tar lister: reads each 512-byte header of an archive and prints
   the member names, as `tar -tf` does. Test target for the debugger. */
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

struct archive { FILE *file; unsigned char *block; unsigned long long size; };

__attribute__((noinline)) static unsigned char *read_block(struct archive *a, size_t n) {
    if (fread(a->block, 1, n, a->file) != n) return NULL;
    return a->block;
}

__attribute__((noinline)) int read_header(struct archive *a) {
    unsigned char *h = read_block(a, 0x200);
    if (h == NULL) {
        return 1;
    }
    if (memcmp(h + 0x101, "ustar", 5) != 0) {
        return 2;
    }
    unsigned long long size = strtoul((char *)h + 0x7c, 0, 8);
    a->size = size;
    return 0;
}

int main(int argc, char **argv) {
    if (argc < 2) { fprintf(stderr, "usage: tarcheck FILE\n"); return 64; }
    struct archive a = { fopen(argv[1], "rb"), malloc(0x200), 0 };
    if (!a.file) { perror(argv[1]); return 66; }
    for (;;) {
        int status = read_header(&a);
        if (status == 1) break;
        if (status == 2) { fprintf(stderr, "tarcheck: This does not look like a tar archive\n"); return 2; }
        if (a.block[0] == 0) break;
        printf("%.100s\n", (char *)a.block);
        fflush(stdout);
        fseek(a.file, (long)((a.size + 511) / 512 * 512), SEEK_CUR);
    }
    return 0;
}
