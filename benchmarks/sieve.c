#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>

static int64_t sieve(int64_t limit) {
    uint8_t *composite = calloc((size_t)limit, 1);
    int64_t count = 0;
    for (int64_t p = 2; p < limit; p++) {
        if (!composite[p]) {
            count++;
            for (int64_t m = p * p; m < limit; m += p) {
                composite[m] = 1;
            }
        }
    }
    free(composite);
    return count;
}

int main(void) {
    printf("%lld\n", (long long)sieve(1000000));
    return 0;
}
