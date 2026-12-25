// A simulated network share, for docs/perf/content.md: a read-only view of a folder that costs
// what a share does. Each look at a file's attributes, each open, each listing and each read
// request takes a round trip, and the bytes read go over one link of a given speed.
//
//   cc -O2 -o simshare simshare.c $(pkg-config --cflags --libs fuse3)
//   ./simshare SRC MNT ROUND_TRIP_US LINK_MBIT
//   target/release/examples/search MNT zebra --share
//   fusermount3 -u MNT
//
// It is mounted as fuse.sshfs, which the app takes for a share. SIGUSR1 appends the requests
// counted since the last one to /tmp/simshare.log. SIGSTOP makes it a server that is gone.
#define FUSE_USE_VERSION 312
#define _GNU_SOURCE
#include <dirent.h>
#include <errno.h>
#include <fcntl.h>
#include <fuse3/fuse.h>
#include <pthread.h>
#include <signal.h>
#include <stdatomic.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/stat.h>
#include <time.h>
#include <unistd.h>
static char src[4096];
static long rtt_us;
static double bytes_per_us;
static pthread_mutex_t link_mu = PTHREAD_MUTEX_INITIALIZER;
static double link_free; // us
static atomic_long n_attr, n_open, n_read, n_bytes, now_in, peak_in, n_dir;
static double now_us(void) {
    struct timespec t;
    clock_gettime(CLOCK_MONOTONIC, &t);
    return t.tv_sec * 1e6 + t.tv_nsec / 1e3;
}
static void until(double at) {
    double n = now_us();
    if (at > n) {
        double d = at - n;
        struct timespec t = {(time_t)(d / 1e6), (long)((d - 1e6 * (long)(d / 1e6)) * 1e3)};
        nanosleep(&t, 0);
    }
}
static void trip(long bytes) {
    long in = atomic_fetch_add(&now_in, 1) + 1, p = atomic_load(&peak_in);
    while (in > p && !atomic_compare_exchange_weak(&peak_in, &p, in))
        ;
    double start = now_us(), end = start + rtt_us;
    if (bytes > 0 && bytes_per_us > 0) {
        pthread_mutex_lock(&link_mu);
        double b = start + rtt_us / 2.0;
        if (link_free > b)
            b = link_free;
        link_free = b + bytes / bytes_per_us;
        end = link_free + rtt_us / 2.0;
        pthread_mutex_unlock(&link_mu);
    }
    until(end);
    atomic_fetch_sub(&now_in, 1);
}
static void at(char *o, const char *p) {
    snprintf(o, 8192, "%s%s", src, p);
}
static int f_getattr(const char *p, struct stat *s, struct fuse_file_info *fi) {
    (void)fi;
    char b[8192];
    at(b, p);
    atomic_fetch_add(&n_attr, 1);
    trip(0);
    return lstat(b, s) ? -errno : 0;
}
static int f_open(const char *p, struct fuse_file_info *fi) {
    char b[8192];
    at(b, p);
    atomic_fetch_add(&n_open, 1);
    trip(0);
    int fd = open(b, O_RDONLY);
    if (fd < 0)
        return -errno;
    fi->fh = fd;
    return 0;
}
static int f_read(const char *p, char *buf, size_t n, off_t o, struct fuse_file_info *fi) {
    (void)p;
    ssize_t r = pread(fi->fh, buf, n, o);
    if (r < 0)
        return -errno;
    atomic_fetch_add(&n_read, 1);
    atomic_fetch_add(&n_bytes, r);
    trip(r);
    return r;
}
static int f_release(const char *p, struct fuse_file_info *fi) {
    (void)p;
    close(fi->fh);
    return 0;
}
static int f_readdir(const char *p, void *buf, fuse_fill_dir_t fill, off_t o,
                     struct fuse_file_info *fi, enum fuse_readdir_flags fl) {
    (void)o;
    (void)fi;
    (void)fl;
    char b[8192];
    at(b, p);
    atomic_fetch_add(&n_dir, 1);
    trip(0);
    DIR *d = opendir(b);
    if (!d)
        return -errno;
    struct dirent *e;
    while ((e = readdir(d))) {
        struct stat s;
        memset(&s, 0, sizeof s);
        if (fstatat(dirfd(d), e->d_name, &s, AT_SYMLINK_NOFOLLOW))
            continue;
        if (fill(buf, e->d_name, &s, 0, FUSE_FILL_DIR_PLUS))
            break;
    }
    closedir(d);
    return 0;
}
static void report(int sig) {
    (void)sig;
    char b[300];
    int n = snprintf(b, sizeof b,
                     "getattr=%ld open=%ld read=%ld readdir=%ld MB=%.1f peak_in_flight=%ld\n",
                     atomic_exchange(&n_attr, 0), atomic_exchange(&n_open, 0),
                     atomic_exchange(&n_read, 0), atomic_exchange(&n_dir, 0),
                     atomic_exchange(&n_bytes, 0) / 1e6, atomic_exchange(&peak_in, 0));
    int fd = open("/tmp/simshare.log", O_WRONLY | O_CREAT | O_APPEND, 0644);
    if (write(fd, b, n) < 0) {
    }
    close(fd);
}
static void *f_init(struct fuse_conn_info *c, struct fuse_config *cfg) {
    c->max_readahead = 1 << 20;
    c->max_background = 512;
    c->congestion_threshold = 400;
    c->max_read = 1 << 20;
    cfg->attr_timeout = 1;
    cfg->entry_timeout = 1;
    cfg->kernel_cache = 0;
    signal(SIGUSR1, report);
    return 0;
}
static const struct fuse_operations ops = {.getattr = f_getattr,
                                           .open = f_open,
                                           .read = f_read,
                                           .release = f_release,
                                           .readdir = f_readdir,
                                           .init = f_init};
int main(int c, char **v) {
    if (c < 5)
        return 2;
    if (!realpath(v[1], src))
        return 1;
    rtt_us = atol(v[3]);
    double mbit = atof(v[4]);
    bytes_per_us = mbit / 8;
    char *a[] = {v[0], v[2], "-o",
                 "subtype=sshfs,ro,max_read=1048576,max_threads=256,max_idle_threads=64", 0};
    return fuse_main(4, a, &ops, 0);
}
