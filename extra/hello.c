#include <stdio.h>

int main(void)
{
#if defined(__riscv) && (__riscv_xlen == 64)
    printf("Hello, World! (riscv64)\n");
#elif defined(__loongarch__)
    printf("Hello, World! (loongarch64)\n");
#else
    printf("Hello, World!\n");
#endif
    return 0;
}
