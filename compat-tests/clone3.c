#define _GNU_SOURCE

#include <errno.h>
#include <signal.h>
#include <stdint.h>
#include <stdio.h>
#include <string.h>
#include <sys/syscall.h>
#include <sys/wait.h>
#include <unistd.h>

#ifndef SYS_clone3
#define SYS_clone3 435
#endif

/* Linux clone_args 第 0 版由前八个 u64 字段组成。 */
#define CLONE_ARGS_SIZE_VER0 64U

struct clone_args {
    uint64_t flags;
    uint64_t pidfd;
    uint64_t child_tid;
    uint64_t parent_tid;
    uint64_t exit_signal;
    uint64_t stack;
    uint64_t stack_size;
    uint64_t tls;
    uint64_t set_tid;
    uint64_t set_tid_size;
    uint64_t cgroup;
};

static int check_basic_clone(void)
{
    struct clone_args args;

    memset(&args, 0, sizeof(args));
    args.exit_signal = SIGCHLD;

    errno = 0;
    int failed = 0;
    long ret = syscall(SYS_clone3, &args, CLONE_ARGS_SIZE_VER0);
    if (ret == 0) {
        _exit(42);
    }
    if (ret == -1) {
        fprintf(stderr,"clone3() failed: %d\n",errno);
        failed = 1;
    }
    if (ret > 0) {
        int status = 0;
        if(waitpid((pid_t)ret,&status,0) != (pid_t)ret){
            fprintf(stderr,"waitpid() failed: %d\n",errno);
            failed = 1;
        }
        else if(!WIFEXITED(status) || WEXITSTATUS(status) != 42){
            fprintf(stderr,"child exited with unexpected status: %d\n",status);
            failed = 1;
        }
    }

    return failed;
}

static int check_invalid_args(void)
{
    int failed = 0;
    errno = 0;
    long ret = syscall(SYS_clone3, (struct clone_args *)1, CLONE_ARGS_SIZE_VER0);
    if (ret != -1 || errno != EFAULT) {
        fprintf(stderr, "clone3(1, %u) returned %d, errno %d\n",
                CLONE_ARGS_SIZE_VER0, (int)ret, errno);
        failed = 1;
    }
    return failed;
}

static int check_invalid_sizes(void)
{
    struct clone_args args;

    memset(&args, 0, sizeof(args));
    args.exit_signal = SIGCHLD;

    int failed = 0;
    errno = 0;
    long ret = syscall(SYS_clone3, &args, CLONE_ARGS_SIZE_VER0-1);
    if (ret != -1 || errno != EINVAL) {
        fprintf(stderr, "clone3(&args, %u) returned %d, errno %d\n",
                CLONE_ARGS_SIZE_VER0 - 1, (int)ret, errno);
        failed = 1;
    }
    return failed;
}

int main(void)
{
    int failed = 0;

    failed |= check_basic_clone();
    failed |= check_invalid_args();
    failed |= check_invalid_sizes();

    if (failed != 0) {
        fputs("FAIL clone3\n", stderr);
        return 1;
    }

    puts("PASS clone3");
    return 0;
}
