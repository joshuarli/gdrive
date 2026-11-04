#define FUSE_USE_VERSION 35
#define FUSE_DARWIN_ENABLE_EXTENSIONS 0
#include "CFuseBridge.h"
#include <fuse_lowlevel.h>
#include <errno.h>
#include <stdlib.h>
#include <string.h>
#include <sys/stat.h>
#include <unistd.h>

struct context {
    void *owner;
    gcsf_dispatch dispatch;
};

struct gcsf_directory_buffer {
    fuse_req_t request;
    char *bytes;
    size_t size;
    size_t capacity;
};

static void send(fuse_req_t request, gcsf_call *call) {
    struct context *context = fuse_req_userdata(request);
    call->request = request;
    context->dispatch(context->owner, call);
}

static void lookup(fuse_req_t req, fuse_ino_t parent, const char *name) {
    gcsf_call call = { .operation = GCSF_LOOKUP, .inode = parent, .name = name };
    send(req, &call);
}

static void forget(fuse_req_t req, fuse_ino_t inode, uint64_t count) {
    (void)inode;
    (void)count;
    fuse_reply_none(req);
}

static void getattr_cb(fuse_req_t req, fuse_ino_t inode, struct fuse_file_info *fi) {
    (void)fi;
    gcsf_call call = { .operation = GCSF_GETATTR, .inode = inode };
    send(req, &call);
}

static void readdir_cb(fuse_req_t req, fuse_ino_t inode, size_t size, off_t offset, struct fuse_file_info *fi) {
    (void)fi;
    gcsf_call call = { .operation = GCSF_READDIR, .inode = inode, .size = size, .offset = offset };
    send(req, &call);
}

static void open_cb(fuse_req_t req, fuse_ino_t inode, struct fuse_file_info *fi) {
    gcsf_call call = { .operation = GCSF_OPEN, .inode = inode, .flags = (uint32_t)fi->flags };
    send(req, &call);
}

static void read_cb(fuse_req_t req, fuse_ino_t inode, size_t size, off_t offset, struct fuse_file_info *fi) {
    (void)fi;
    gcsf_call call = { .operation = GCSF_READ, .inode = inode, .size = size, .offset = offset };
    send(req, &call);
}

static void write_cb(fuse_req_t req, fuse_ino_t inode, const char *bytes, size_t size, off_t offset, struct fuse_file_info *fi) {
    (void)fi;
    gcsf_call call = { .operation = GCSF_WRITE, .inode = inode, .bytes = bytes, .size = size, .offset = offset };
    send(req, &call);
}

static void create_cb(fuse_req_t req, fuse_ino_t parent, const char *name, mode_t mode, struct fuse_file_info *fi) {
    gcsf_call call = { .operation = GCSF_CREATE, .inode = parent, .name = name, .mode = mode, .flags = (uint32_t)fi->flags };
    send(req, &call);
}

static void mkdir_cb(fuse_req_t req, fuse_ino_t parent, const char *name, mode_t mode) {
    gcsf_call call = { .operation = GCSF_MKDIR, .inode = parent, .name = name, .mode = mode };
    send(req, &call);
}

static void unlink_cb(fuse_req_t req, fuse_ino_t parent, const char *name) {
    gcsf_call call = { .operation = GCSF_UNLINK, .inode = parent, .name = name };
    send(req, &call);
}

static void rmdir_cb(fuse_req_t req, fuse_ino_t parent, const char *name) {
    gcsf_call call = { .operation = GCSF_RMDIR, .inode = parent, .name = name };
    send(req, &call);
}

static void rename_cb(fuse_req_t req, fuse_ino_t parent, const char *name, fuse_ino_t other, const char *other_name, unsigned int flags) {
    gcsf_call call = { .operation = GCSF_RENAME, .inode = parent, .other_inode = other, .name = name, .other_name = other_name, .flags = flags };
    send(req, &call);
}

static void setattr_cb(fuse_req_t req, fuse_ino_t inode, struct stat *attr, int flags, struct fuse_file_info *fi) {
    (void)fi;
    gcsf_call call = {
        .operation = GCSF_SETATTR,
        .inode = inode,
        .flags = (uint32_t)flags,
        .mode = attr->st_mode,
        .uid = attr->st_uid,
        .gid = attr->st_gid,
        .new_size = attr->st_size,
        .modified_seconds = attr->st_mtimespec.tv_sec,
        .modified_nanoseconds = attr->st_mtimespec.tv_nsec
    };
    send(req, &call);
}

static void flush_cb(fuse_req_t req, fuse_ino_t inode, struct fuse_file_info *fi) {
    (void)fi;
    gcsf_call call = { .operation = GCSF_FLUSH, .inode = inode };
    send(req, &call);
}

static void fsync_cb(fuse_req_t req, fuse_ino_t inode, int datasync, struct fuse_file_info *fi) {
    (void)fi;
    gcsf_call call = { .operation = GCSF_FSYNC, .inode = inode, .flags = (uint32_t)datasync };
    send(req, &call);
}

static void release_cb(fuse_req_t req, fuse_ino_t inode, struct fuse_file_info *fi) {
    (void)fi;
    gcsf_call call = { .operation = GCSF_RELEASE, .inode = inode };
    send(req, &call);
}

static void getxattr_cb(fuse_req_t req, fuse_ino_t inode, const char *name, size_t size) {
    gcsf_call call = { .operation = GCSF_GETXATTR, .inode = inode, .name = name, .size = size };
    send(req, &call);
}

static void setxattr_cb(fuse_req_t req, fuse_ino_t inode, const char *name, const char *bytes, size_t size, int flags) {
    gcsf_call call = { .operation = GCSF_SETXATTR, .inode = inode, .name = name, .bytes = bytes, .size = size, .flags = (uint32_t)flags };
    send(req, &call);
}

static void listxattr_cb(fuse_req_t req, fuse_ino_t inode, size_t size) {
    gcsf_call call = { .operation = GCSF_LISTXATTR, .inode = inode, .size = size };
    send(req, &call);
}

static void removexattr_cb(fuse_req_t req, fuse_ino_t inode, const char *name) {
    gcsf_call call = { .operation = GCSF_REMOVEXATTR, .inode = inode, .name = name };
    send(req, &call);
}

static struct stat make_stat(const gcsf_attributes *source) {
    struct stat st = {0};
    st.st_ino = source->inode;
    st.st_mode = source->mode;
    st.st_nlink = source->links;
    st.st_uid = getuid();
    st.st_gid = getgid();
    st.st_size = source->size;
    st.st_mtimespec.tv_sec = source->modified_seconds;
    st.st_mtimespec.tv_nsec = source->modified_nanoseconds;
    return st;
}

uint32_t gcsf_rename_noreplace(void) { return RENAME_NOREPLACE; }
uint32_t gcsf_setattr_mtime(void) { return FUSE_SET_ATTR_MTIME; }
uint32_t gcsf_setattr_mtime_now(void) { return FUSE_SET_ATTR_MTIME_NOW; }
uint32_t gcsf_setattr_timestamps(void) {
    return FUSE_SET_ATTR_ATIME | FUSE_SET_ATTR_ATIME_NOW | FUSE_SET_ATTR_MTIME | FUSE_SET_ATTR_MTIME_NOW;
}

int gcsf_fuse_run(const char *mountpoint, void *owner, gcsf_dispatch dispatch, gcsf_drain drain, int *loop_status) {
    char *options[] = { "gcsf", "-o", "backend=fskit" };
    struct fuse_args args = FUSE_ARGS_INIT(3, options);
    struct context context = { .owner = owner, .dispatch = dispatch };
    struct fuse_lowlevel_ops ops = {
        .lookup = lookup, .forget = forget, .getattr = getattr_cb, .readdir = readdir_cb,
        .open = open_cb, .read = read_cb, .write = write_cb, .create = create_cb,
        .mkdir = mkdir_cb, .unlink = unlink_cb, .rmdir = rmdir_cb, .rename = rename_cb,
        .setattr = setattr_cb, .flush = flush_cb, .fsync = fsync_cb, .release = release_cb,
        .getxattr = getxattr_cb, .setxattr = setxattr_cb, .listxattr = listxattr_cb, .removexattr = removexattr_cb
    };
    struct fuse_session *session = fuse_session_new(&args, &ops, sizeof(ops), &context);
    if (!session) { fuse_opt_free_args(&args); return EIO; }
    if (fuse_set_signal_handlers(session) != 0) {
        fuse_session_destroy(session);
        fuse_opt_free_args(&args);
        return EIO;
    }
    if (fuse_session_mount(session, mountpoint) != 0) {
        fuse_remove_signal_handlers(session);
        fuse_session_destroy(session);
        fuse_opt_free_args(&args);
        return EIO;
    }
    int result = fuse_session_loop(session);
    fuse_session_unmount(session);
    drain(owner);
    fuse_remove_signal_handlers(session);
    fuse_session_destroy(session);
    fuse_opt_free_args(&args);
    if (loop_status) {
        *loop_status = result;
    }
    return 0;
}

void gcsf_reply_error(void *request, int error) { fuse_reply_err(request, error); }
void gcsf_reply_attributes(void *request, const gcsf_attributes *attributes) {
    struct stat st = make_stat(attributes);
    fuse_reply_attr(request, &st, 0);
}
void gcsf_reply_entry(void *request, const gcsf_attributes *attributes) {
    struct fuse_entry_param entry = {0};
    entry.ino = attributes->inode;
    entry.attr = make_stat(attributes);
    fuse_reply_entry(request, &entry);
}
void gcsf_reply_open(void *request, uint32_t flags) {
    struct fuse_file_info fi = {0};
    fi.flags = (int)flags;
    fi.direct_io = 1;
    fuse_reply_open(request, &fi);
}
void gcsf_reply_create(void *request, const gcsf_attributes *attributes, uint32_t flags) {
    struct fuse_entry_param entry = {0};
    struct fuse_file_info fi = {0};
    entry.ino = attributes->inode;
    entry.attr = make_stat(attributes);
    fi.flags = (int)flags;
    fi.direct_io = 1;
    fuse_reply_create(request, &entry, &fi);
}
void gcsf_reply_bytes(void *request, const void *bytes, size_t length) { fuse_reply_buf(request, bytes, length); }
void gcsf_reply_written(void *request, size_t length) { fuse_reply_write(request, length); }
void gcsf_reply_xattr_size(void *request, size_t length) { fuse_reply_xattr(request, length); }

gcsf_directory_buffer *gcsf_directory_create(void *request, size_t capacity) {
    gcsf_directory_buffer *buffer = calloc(1, sizeof(*buffer));
    if (!buffer) return NULL;
    buffer->request = request;
    buffer->capacity = capacity;
    buffer->bytes = malloc(capacity ? capacity : 1);
    if (!buffer->bytes) { free(buffer); return NULL; }
    return buffer;
}
int gcsf_directory_add(gcsf_directory_buffer *buffer, const char *name, uint64_t inode, uint32_t mode, int64_t next_offset) {
    struct stat st = {0};
    st.st_ino = inode;
    st.st_mode = mode;
    size_t needed = fuse_add_direntry(buffer->request, NULL, 0, name, &st, next_offset);
    if (needed > buffer->capacity - buffer->size) return 0;
    fuse_add_direntry(buffer->request, buffer->bytes + buffer->size, needed, name, &st, next_offset);
    buffer->size += needed;
    return 1;
}
void gcsf_directory_reply(gcsf_directory_buffer *buffer) { fuse_reply_buf(buffer->request, buffer->bytes, buffer->size); }
void gcsf_directory_destroy(gcsf_directory_buffer *buffer) { free(buffer->bytes); free(buffer); }
