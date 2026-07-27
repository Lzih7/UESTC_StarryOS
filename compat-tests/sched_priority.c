#define _GNU_SOURCE

#include <errno.h>
#include <sched.h>
#include <stdio.h>

struct policy_case {
    const char *name;
    int policy;
    int expected_min;
    int expected_max;
};

static int check_policy(const struct policy_case *test)
{
    int failed = 0;
    int actual_min;
    int actual_max;

    errno = 0;
    actual_min = sched_get_priority_min(test->policy);
    if (actual_min != test->expected_min) {
        fprintf(stderr,
                "FAIL %s: min=%d, expected=%d, errno=%d\n",
                test->name, actual_min, test->expected_min, errno);
        failed = 1;
    }

    errno = 0;
    actual_max = sched_get_priority_max(test->policy);
    if (actual_max != test->expected_max) {
        fprintf(stderr,
                "FAIL %s: max=%d, expected=%d, errno=%d\n",
                test->name, actual_max, test->expected_max, errno);
        failed = 1;
    }

    return failed;
}

static int check_valid_policies(void)
{
    static const struct policy_case supported_cases[] = {
        { "SCHED_OTHER", SCHED_OTHER, 0, 0 },
        { "SCHED_FIFO", SCHED_FIFO, 1, 99 },
        { "SCHED_RR", SCHED_RR, 1, 99 },
        { "SCHED_BATCH", SCHED_BATCH, 0, 0 },
        { "SCHED_IDLE", SCHED_IDLE, 0, 0 },
        { "SCHED_DEADLINE", SCHED_DEADLINE, 0, 0 },
    };
    size_t i;
    int failed = 0;

    for (i = 0; i < sizeof(supported_cases) / sizeof(supported_cases[0]); i++) {
        failed |= check_policy(&supported_cases[i]);
    }

    return failed;
}

static int check_invalid_policies(void)
{
    static const int invalid_policies[] = {
        123,
        10,
        -1,
        -99,
    };
    size_t i;
    int failed =0;

    for (i=0; i < sizeof(invalid_policies) / sizeof(invalid_policies[0]); i++) {
        errno = 0;
        int min = sched_get_priority_min(invalid_policies[i]);
        if (min != -1 || errno != EINVAL) {
            fprintf(stderr,
                    "FAIL invalid policy %d: min=%d, expected=-1, errno=%d, expected=%d\n",
                    invalid_policies[i], min, errno, EINVAL);
            failed = 1;
        }
        errno = 0;
        int max = sched_get_priority_max(invalid_policies[i]);
        if (max != -1 || errno != EINVAL) {
            fprintf(stderr,
                    "FAIL invalid policy %d: max=%d, expected=-1, errno=%d, expected=%d\n",
                    invalid_policies[i], max, errno, EINVAL);
            failed = 1; 
    }
  }
    return failed;
}
int main(void)
{
    if (check_valid_policies() != 0 || check_invalid_policies() != 0) {
        fputs("FAIL sched_priority: test implementation is incomplete\n", stderr);
        return 1;
    }

    puts("PASS sched_priority");
    return 0;
}
