// ABI bridge to the pinned file-local registrations and frame encoder.
// All scenario logic and synthetic I/O live in ldn.rs and ldn_mock.rs.
#include "hle.h"
#include "net_socket.h"
#include <arpa/inet.h>
#include <netinet/in.h>
#include <poll.h>
#include <stdatomic.h>
#include <sys/socket.h>
#include <sys/time.h>
#include "mock.h"
#define dm_ldn_teardown ref_dm_ldn_teardown
#include "hle_ldn.c"
#undef dm_ldn_teardown
#include "restore.h"

__thread _Atomic int dm_host_work;
__typeof__(&ldn_encode) const fixture_encode = ldn_encode;
const hle_force_ent *const reference[29] = {
#define SERVICE(i, name) [i] = &hle_force_##name,
#include "services.h"
#undef SERVICE
};

// Stable Rust cannot define Darwin C variadic callbacks.
extern int fixture_flags(int fd, int op, int val);
int fixture_fcntl(int fd, int op, ...) {
    if (op == F_GETFL)
        return fixture_flags(fd, op, 0);
    va_list args;
    va_start(args, op);
    int val = va_arg(args, int);
    va_end(args);
    return fixture_flags(fd, op, val);
}
