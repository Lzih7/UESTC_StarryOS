#include <pthread.h>
#include <stdio.h>
#include <string.h>
#include <unistd.h>

static void *waiter(void *unused) {
    (void)unused;
    for (;;) sleep(1);
    return 0;
}

int main(int argc, char **argv) {
    if (argc == 2 && !strcmp(argv[1], "--after-exec")) {
        puts("PASS multithread_exec");
        return 0;
    }
    pthread_t thread;
    if (pthread_create(&thread, 0, waiter, 0)) return 1;
    char *args[] = { argv[0], "--after-exec", 0 };
    execv(argv[0], args);
    perror("execv");
    return 1;
}
