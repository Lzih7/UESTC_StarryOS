#include <limits.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>

int main(int argc, char **argv) {
    (void)argc;
    char path[PATH_MAX], expected[PATH_MAX];
    ssize_t n = readlink("/proc/self/exe", path, sizeof(path) - 1);
    if (n < 0) { perror("readlink"); return 1; }
    path[n] = '\0';
    if (!realpath(argv[0], expected)) { perror("realpath"); return 1; }
    if (strcmp(path, expected) != 0) {
        fprintf(stderr, "FAIL: got %s, expected %s\n", path, expected);
        return 1;
    }
    puts("PASS proc_self_exe");
    return 0;
}
