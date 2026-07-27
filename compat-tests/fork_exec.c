#include <pthread.h>
#include <stdio.h>
#include <string.h>
#include <sys/wait.h>
#include <unistd.h>

static void *sibling(void *unused) {
    (void)unused;
    sleep(1);
    return 0;
}

int main(int argc, char **argv) {
    if (argc == 2 && !strcmp(argv[1], "--child")) return 42;
    pthread_t thread;
    if (pthread_create(&thread, 0, sibling, 0)) return 1;
    pid_t pid = fork();
    if (pid == 0) {
        char *args[] = { argv[0], "--child", 0 };
        execv(argv[0], args);
        _exit(127);
    }
    int status;
    if (pid < 0 || waitpid(pid, &status, 0) != pid || !WIFEXITED(status) ||
        WEXITSTATUS(status) != 42 || pthread_join(thread, 0))
        return 1;
    puts("PASS fork_exec");
    return 0;
}
