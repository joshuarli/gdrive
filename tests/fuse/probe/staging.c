#define FUSE_USE_VERSION 35
#include <fuse_lowlevel.h>
#include <errno.h>
#include <fcntl.h>
#include <stdbool.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/stat.h>
#include <unistd.h>

static char staged[1024];
static char remote[1024];
static char fail_staging[1024];
static char offline[1024];
static char failed_upload[1024];
static char hold_staging[1024];
static char staging_entered[1024];
static char hold_sync[1024];
static char sync_entered[1024];
static bool poisoned;

static int read_file(const char *path, char **data, size_t *size) {
    int fd = open(path, O_RDONLY);
    if (fd < 0) return errno;
    struct stat st;
    if (fstat(fd, &st) != 0 || st.st_size < 0 || st.st_size > 1024 * 1024) {
        close(fd);
        return EIO;
    }
    *size = (size_t)st.st_size;
    *data = malloc(*size + 1);
    if (!*data) { close(fd); return ENOMEM; }
    size_t count = 0;
    while (count < *size) {
        ssize_t n = read(fd, *data + count, *size - count);
        if (n <= 0) { free(*data); close(fd); return EIO; }
        count += (size_t)n;
    }
    if (close(fd) != 0) { free(*data); return EIO; }
    return 0;
}

static int replace_file(const char *path, const char *data, size_t size) {
    char temp[1050];
    if (snprintf(temp, sizeof(temp), "%s.XXXXXX", path) >= (int)sizeof(temp)) return ENAMETOOLONG;
    int fd = mkstemp(temp);
    if (fd < 0) return errno;
    int error = 0;
    size_t count = 0;
    while (count < size) {
        ssize_t n = write(fd, data + count, size - count);
        if (n <= 0) { error = EIO; break; }
        count += (size_t)n;
    }
    if (!error && fsync(fd) != 0) error = errno;
    if (close(fd) != 0 && !error) error = errno;
    if (!error && rename(temp, path) != 0) error = errno;
    if (error) unlink(temp);
    return error;
}

static const char *status(void) {
    if (access(failed_upload, F_OK) == 0) return "failed\n";
    char *local_data = NULL, *remote_data = NULL;
    size_t local_size = 0, remote_size = 0;
    int a = read_file(staged, &local_data, &local_size);
    int b = read_file(remote, &remote_data, &remote_size);
    bool same = !a && !b && local_size == remote_size && !memcmp(local_data, remote_data, local_size);
    free(local_data);
    free(remote_data);
    return same ? "committed\n" : "pending\n";
}

static int attributes(fuse_ino_t inode, struct stat *st) {
    memset(st, 0, sizeof(*st));
    st->st_ino = inode;
    st->st_uid = getuid();
    st->st_gid = getgid();
    st->st_nlink = 1;
    if (inode == FUSE_ROOT_ID) { st->st_mode = S_IFDIR | 0555; st->st_nlink = 2; return 0; }
    if (inode == 2) {
        struct stat file;
        if (stat(staged, &file) != 0) return errno;
        st->st_mode = S_IFREG | 0666;
        st->st_size = file.st_size;
        return 0;
    }
    return ENOENT;
}

static void lookup(fuse_req_t req, fuse_ino_t parent, const char *name) {
    fuse_ino_t inode = 0;
    if (parent == FUSE_ROOT_ID && !strcmp(name, "data")) inode = 2;
    if (!inode) { fuse_reply_err(req, ENOENT); return; }
    struct fuse_entry_param entry = {0};
    entry.ino = inode;
    int error = attributes(inode, &entry.attr);
    if (error) { fuse_reply_err(req, error); return; }
    fuse_reply_entry(req, &entry);
}

static void getattr_cb(fuse_req_t req, fuse_ino_t inode, struct fuse_file_info *fi) {
    (void)fi;
    struct stat st;
    int error = attributes(inode, &st);
    if (error) { fuse_reply_err(req, error); return; }
    fuse_reply_attr(req, &st, 0);
}

static void open_cb(fuse_req_t req, fuse_ino_t inode, struct fuse_file_info *fi) {
    if (inode != 2) { fuse_reply_err(req, ENOENT); return; }
    fi->direct_io = 1;
    fuse_reply_open(req, fi);
}

static void read_cb(fuse_req_t req, fuse_ino_t inode, size_t size, off_t offset, struct fuse_file_info *fi) {
    (void)fi;
    if (offset < 0) { fuse_reply_err(req, EINVAL); return; }
    if (inode != 2) { fuse_reply_err(req, EINVAL); return; }
    char *allocated = NULL;
    size_t length;
    int error = read_file(staged, &allocated, &length);
    if (error) { fuse_reply_err(req, error); return; }
    const char *data = allocated;
    if ((size_t)offset >= length) fuse_reply_buf(req, NULL, 0);
    else {
        size_t remaining = length - (size_t)offset;
        fuse_reply_buf(req, data + offset, size < remaining ? size : remaining);
    }
    free(allocated);
}

static void write_cb(fuse_req_t req, fuse_ino_t inode, const char *data, size_t size, off_t offset, struct fuse_file_info *fi) {
    (void)fi;
    if (inode != 2 || offset < 0 || size > 1024 * 1024 || (uint64_t)offset > 1024 * 1024 - size) {
        fuse_reply_err(req, EINVAL);
        return;
    }
    if (access(hold_staging, F_OK) == 0) {
        int fd = open(staging_entered, O_WRONLY | O_CREAT | O_TRUNC, 0600);
        if (fd < 0) { fuse_reply_err(req, errno); return; }
        close(fd);
        for (int i = 0; i < 3000 && access(hold_staging, F_OK) == 0; i++) usleep(10000);
        if (access(hold_staging, F_OK) == 0) { fuse_reply_err(req, ETIMEDOUT); return; }
    }
    if (poisoned || access(fail_staging, F_OK) == 0) {
        poisoned = true;
        fuse_reply_err(req, EIO);
        return;
    }
    char *old = NULL;
    size_t old_size = 0;
    int error = read_file(staged, &old, &old_size);
    if (error) { poisoned = true; fuse_reply_err(req, error); return; }
    size_t end = (size_t)offset + size;
    size_t length = old_size > end ? old_size : end;
    char *next = calloc(length + 1, 1);
    if (!next) { free(old); poisoned = true; fuse_reply_err(req, ENOMEM); return; }
    memcpy(next, old, old_size);
    memcpy(next + offset, data, size);
    error = replace_file(staged, next, length);
    free(next);
    free(old);
    if (error) { poisoned = true; fuse_reply_err(req, error); return; }
    fuse_reply_write(req, size);
}

int main(int argc, char **argv) {
    if (argc != 3) { fprintf(stderr, "usage: %s MOUNTPOINT CONTROL\n", argv[0]); return 2; }
    if (snprintf(staged, sizeof(staged), "%s/staged", argv[2]) >= (int)sizeof(staged) ||
        snprintf(remote, sizeof(remote), "%s/remote", argv[2]) >= (int)sizeof(remote) ||
        snprintf(fail_staging, sizeof(fail_staging), "%s/fail-staging", argv[2]) >= (int)sizeof(fail_staging) ||
        snprintf(offline, sizeof(offline), "%s/offline", argv[2]) >= (int)sizeof(offline) ||
        snprintf(failed_upload, sizeof(failed_upload), "%s/failed-upload", argv[2]) >= (int)sizeof(failed_upload) ||
        snprintf(hold_staging, sizeof(hold_staging), "%s/hold-staging", argv[2]) >= (int)sizeof(hold_staging) ||
        snprintf(staging_entered, sizeof(staging_entered), "%s/staging-entered", argv[2]) >= (int)sizeof(staging_entered) ||
        snprintf(hold_sync, sizeof(hold_sync), "%s/hold-sync", argv[2]) >= (int)sizeof(hold_sync) ||
        snprintf(sync_entered, sizeof(sync_entered), "%s/sync-entered", argv[2]) >= (int)sizeof(sync_entered)) return 2;
    if (!strcmp(argv[1], "status")) { fputs(status(), stdout); return 0; }
    if (!strcmp(argv[1], "sync")) {
        if (access(offline, F_OK) == 0) {
            int error = replace_file(failed_upload, "failed", 6);
            return error ? error : EIO;
        }
        char *bytes = NULL;
        size_t length = 0;
        int error = read_file(staged, &bytes, &length);
        if (!error && access(hold_sync, F_OK) == 0) {
            int fd = open(sync_entered, O_WRONLY | O_CREAT | O_TRUNC, 0600);
            if (fd < 0) error = errno;
            else {
                close(fd);
                for (int i = 0; i < 3000 && access(hold_sync, F_OK) == 0; i++) usleep(10000);
                if (access(hold_sync, F_OK) == 0) error = ETIMEDOUT;
            }
        }
        if (!error) error = replace_file(remote, bytes, length);
        free(bytes);
        if (error) return error;
        if (unlink(failed_upload) != 0 && errno != ENOENT) return errno;
        return 0;
    }
    char *options[] = { argv[0], "-o", "backend=fskit" };
    struct fuse_args args = FUSE_ARGS_INIT(3, options);
    struct fuse_lowlevel_ops ops = { .lookup = lookup, .getattr = getattr_cb, .open = open_cb, .read = read_cb, .write = write_cb };
    struct fuse_session *session = fuse_session_new(&args, &ops, sizeof(ops), NULL);
    if (!session) return 1;
    if (fuse_set_signal_handlers(session) != 0) { fuse_session_destroy(session); return 1; }
    if (fuse_session_mount(session, argv[1]) != 0) {
        fuse_remove_signal_handlers(session);
        fuse_session_destroy(session);
        return 1;
    }
    int result = fuse_session_loop(session);
    fuse_session_unmount(session);
    fuse_remove_signal_handlers(session);
    fuse_session_destroy(session);
    fuse_opt_free_args(&args);
    return result == 0 ? 0 : 1;
}
