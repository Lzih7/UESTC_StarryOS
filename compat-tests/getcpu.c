#define _GNU_SOURCE

#include <errno.h>
#include <stdio.h>
#include <sys/syscall.h>
#include <unistd.h>
#include <limits.h>

static int check_output_values(void)
{
    int failed = 0;
    unsigned node=UINT_MAX;
    unsigned cpu=UINT_MAX;
    errno = 0;
    long ret = syscall(SYS_getcpu, &cpu, &node, NULL);
    if (ret != 0) {
        fprintf(stderr, "FAIL getcpu: syscall failed with errno=%d\n", errno);
        failed = 1;
    } else if (node == 0 && cpu != UINT_MAX){
        printf("getcpu: cpu=%u, node=%u\n", cpu, node);
    } else {
        fprintf(stderr, "FAIL getcpu: invalid output values cpu=%u, node=%u\n", cpu, node);
        failed = 1;
    }
    return failed;
}

static int check_nullable_outputs(void)
{
    int failed = 0;
    errno = 0;
    unsigned node=UINT_MAX;
    unsigned cpu=UINT_MAX;
    long ret = syscall(SYS_getcpu, NULL, NULL, NULL);
    if (ret != 0) {
        fprintf(stderr, "FAIL getcpu: syscall failed with errno=%d\n", errno);
        failed = 1;
    }
    errno = 0;
    ret = syscall(SYS_getcpu, &cpu, NULL, NULL);
    if (ret != 0 || cpu == UINT_MAX) {
        fprintf(stderr, "FAIL getcpu: syscall failed with errno=%d\n", errno);
        failed = 1;
    }
    errno = 0;
    ret = syscall(SYS_getcpu, NULL, &node, NULL);
    if (ret != 0 || node == UINT_MAX) {
        fprintf(stderr, "FAIL getcpu: syscall failed with errno=%d\n", errno);
        failed = 1;
    }
    return failed;
}

static int check_invalid_outputs(void)
{
    int failed = 0;
    errno = 0;
    long ret = syscall(SYS_getcpu, (void *)0x1, (void *)0x1, NULL);
    if (ret != -1 || errno != EFAULT) {
        fprintf(stderr, "FAIL getcpu: syscall failed with errno=%d\n", errno);
        failed = 1;
    }
    errno = 0;
    ret = syscall(SYS_getcpu, (unsigned *)1, NULL, NULL);
    if (ret != -1 || errno != EFAULT) {
        fprintf(stderr, "FAIL getcpu: syscall failed with errno=%d\n", errno);
        failed = 1;
    }
    errno = 0;
    ret = syscall(SYS_getcpu, NULL, (unsigned *)1, NULL);
    if (ret != -1 || errno != EFAULT) {
        fprintf(stderr, "FAIL getcpu: syscall failed with errno=%d\n", errno);
        failed = 1;
    }
    return failed;
}

int main(void)
{
    int failed = 0;

    failed |= check_output_values();
    failed |= check_nullable_outputs();
    failed |= check_invalid_outputs();

    if (failed != 0) {
        fputs("FAIL getcpu: test implementation is incomplete\n", stderr);
        return 1;
    }

    puts("PASS getcpu");
    return 0;
}
