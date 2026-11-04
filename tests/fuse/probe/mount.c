#define FUSE_USE_VERSION 35
#include <fuse_lowlevel.h>
#include <errno.h>
#include <fcntl.h>
#include <stdio.h>
#include <string.h>
#include <sys/stat.h>
#include <unistd.h>

static const char contents[] = "gcsf macfuse probe\n";

static int attributes(fuse_ino_t inode, struct stat *st) {
    memset(st, 0, sizeof(*st));
    st->st_ino = inode;
    st->st_uid = getuid();
    st->st_gid = getgid();
    if (inode == FUSE_ROOT_ID) {
        st->st_mode = S_IFDIR | 0555;
        st->st_nlink = 2;
        return 0;
    }
    if (inode == 2) {
        st->st_mode = S_IFREG | 0444;
        st->st_nlink = 1;
        st->st_size = sizeof(contents) - 1;
        return 0;
    }
    return ENOENT;
}

static void lookup(fuse_req_t req, fuse_ino_t parent, const char *name) {
    if (parent != FUSE_ROOT_ID || strcmp(name, "probe") != 0) {
        fuse_reply_err(req, ENOENT);
        return;
    }
    struct fuse_entry_param entry = {0};
    entry.ino = 2;
    attributes(entry.ino, &entry.attr);
    fuse_reply_entry(req, &entry);
}

static void getattr_cb(fuse_req_t req, fuse_ino_t inode, struct fuse_file_info *fi) {
    (void)fi;
    struct stat st;
    int error = attributes(inode, &st);
    if (error) {
        fuse_reply_err(req, error);
        return;
    }
    fuse_reply_attr(req, &st, 0);
}

static void open_cb(fuse_req_t req, fuse_ino_t inode, struct fuse_file_info *fi) {
    if (inode != 2) {
        fuse_reply_err(req, ENOENT);
        return;
    }
    if ((fi->flags & O_ACCMODE) != O_RDONLY) {
        fuse_reply_err(req, EACCES);
        return;
    }
    fuse_reply_open(req, fi);
}

static void read_cb(fuse_req_t req, fuse_ino_t inode, size_t size, off_t offset, struct fuse_file_info *fi) {
    (void)fi;
    if (inode != 2) {
        fuse_reply_err(req, ENOENT);
        return;
    }
    if (offset < 0) {
        fuse_reply_err(req, EINVAL);
        return;
    }
    size_t length = sizeof(contents) - 1;
    if ((size_t)offset >= length) {
        fuse_reply_buf(req, NULL, 0);
        return;
    }
    size_t available = length - (size_t)offset;
    fuse_reply_buf(req, contents + offset, size < available ? size : available);
}

int main(int argc, char **argv) {
    if (argc != 2) {
        fprintf(stderr, "usage: %s MOUNTPOINT\n", argv[0]);
        return 2;
    }
    char *options[] = { argv[0], "-o", "backend=fskit" };
    struct fuse_args args = FUSE_ARGS_INIT(3, options);
    struct fuse_lowlevel_ops operations = {
        .lookup = lookup,
        .getattr = getattr_cb,
        .open = open_cb,
        .read = read_cb,
    };
    struct fuse_session *session = fuse_session_new(&args, &operations, sizeof(operations), NULL);
    if (!session) return 1;
    if (fuse_set_signal_handlers(session) != 0) {
        fuse_session_destroy(session);
        return 1;
    }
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
