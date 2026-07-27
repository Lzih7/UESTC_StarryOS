#include <stdint.h>
#include <stdio.h>
#include <sys/epoll.h>
#include <sys/eventfd.h>
#include <unistd.h>

int main(void) {
    int efd = eventfd(0, EFD_CLOEXEC | EFD_NONBLOCK);
    int epfd = epoll_create1(EPOLL_CLOEXEC);
    struct epoll_event add = { .events = EPOLLIN, .data.u64 = 0x1234 };
    uint64_t written = 7, readback = 0;
    struct epoll_event got;
    if (efd < 0 || epfd < 0 || epoll_ctl(epfd, EPOLL_CTL_ADD, efd, &add) < 0 ||
        write(efd, &written, sizeof(written)) != sizeof(written) ||
        epoll_wait(epfd, &got, 1, 1000) != 1 || got.data.u64 != 0x1234 ||
        !(got.events & EPOLLIN) || read(efd, &readback, sizeof(readback)) != sizeof(readback) ||
        readback != written || epoll_wait(epfd, &got, 1, 0) != 0) {
        perror("eventfd/epoll");
        return 1;
    }
    close(epfd); close(efd);
    puts("PASS eventfd_epoll");
    return 0;
}
