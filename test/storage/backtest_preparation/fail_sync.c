#define _POSIX_C_SOURCE 200809L
#include <errno.h>
#include <stdint.h>
#include <stdio.h>
#include <sys/prctl.h>
#include <sys/syscall.h>
#include <unistd.h>

/* Linux classic-BPF ABI. The tested image has libc, but no kernel headers. */
struct instruction {
    uint16_t code;
    uint8_t yes, no;
    uint32_t value;
};
struct program {
    uint16_t len;
    struct instruction *instructions;
};

int main(int argc, char *argv[]) {
    if (argc < 2) return 2;
    enum { LOAD_SYSCALL = 0x20, JUMP_EQUAL = 0x15, RETURN = 0x06 };
    enum { RETURN_ERRNO = 0x00050000, ALLOW = 0x7fff0000, FILTER_MODE = 2 };
    struct instruction instructions[] = {
        {LOAD_SYSCALL, 0, 0, 0},
        {JUMP_EQUAL, 1, 0, SYS_fsync},
        {JUMP_EQUAL, 0, 1, SYS_fdatasync},
        {RETURN, 0, 0, RETURN_ERRNO | EIO},
        {RETURN, 0, 0, ALLOW},
    };
    struct program filter = {
        .len = sizeof(instructions) / sizeof(instructions[0]),
        .instructions = instructions,
    };
    if (prctl(PR_SET_NO_NEW_PRIVS, 1UL, 0UL, 0UL, 0UL) != 0 ||
        prctl(PR_SET_SECCOMP, FILTER_MODE, &filter, 0UL, 0UL) != 0) {
        perror("install the test sync restriction");
        return 1;
    }
    if (fsync(-1) != -1 || errno != EIO || fdatasync(-1) != -1 || errno != EIO)
        return 1;
    execv(argv[1], argv + 1);
    perror("start the real Backend ELF");
    return 1;
}
