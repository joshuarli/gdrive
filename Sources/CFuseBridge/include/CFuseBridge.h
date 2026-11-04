#ifndef GCSF_FUSE_BRIDGE_H
#define GCSF_FUSE_BRIDGE_H

#include <stddef.h>
#include <stdint.h>

typedef enum {
    GCSF_LOOKUP = 1,
    GCSF_GETATTR,
    GCSF_READDIR,
    GCSF_OPEN,
    GCSF_READ,
    GCSF_WRITE,
    GCSF_CREATE,
    GCSF_MKDIR,
    GCSF_UNLINK,
    GCSF_RMDIR,
    GCSF_RENAME,
    GCSF_SETATTR,
    GCSF_FLUSH,
    GCSF_FSYNC,
    GCSF_RELEASE,
    GCSF_GETXATTR,
    GCSF_SETXATTR,
    GCSF_LISTXATTR,
    GCSF_REMOVEXATTR
} gcsf_operation;

typedef struct {
    gcsf_operation operation;
    void *request;
    uint64_t inode;
    uint64_t other_inode;
    const char *name;
    const char *other_name;
    const void *bytes;
    size_t size;
    int64_t offset;
    uint32_t flags;
    uint32_t mode;
    uint32_t uid;
    uint32_t gid;
    int64_t new_size;
    int64_t modified_seconds;
    int64_t modified_nanoseconds;
} gcsf_call;

typedef struct {
    uint64_t inode;
    int64_t size;
    uint32_t mode;
    uint32_t links;
    int64_t modified_seconds;
    int64_t modified_nanoseconds;
} gcsf_attributes;

typedef void (*gcsf_dispatch)(void *context, const gcsf_call *call);
typedef void (*gcsf_drain)(void *context);
typedef struct gcsf_directory_buffer gcsf_directory_buffer;

uint32_t gcsf_rename_noreplace(void);
uint32_t gcsf_setattr_mtime(void);
uint32_t gcsf_setattr_mtime_now(void);
uint32_t gcsf_setattr_timestamps(void);
int gcsf_fuse_run(const char *mountpoint, void *owner, gcsf_dispatch dispatch, gcsf_drain drain, int *loop_status);
void gcsf_reply_error(void *request, int error);
void gcsf_reply_attributes(void *request, const gcsf_attributes *attributes);
void gcsf_reply_entry(void *request, const gcsf_attributes *attributes);
void gcsf_reply_open(void *request, uint32_t flags);
void gcsf_reply_create(void *request, const gcsf_attributes *attributes, uint32_t flags);
void gcsf_reply_bytes(void *request, const void *bytes, size_t length);
void gcsf_reply_written(void *request, size_t length);
void gcsf_reply_xattr_size(void *request, size_t length);
gcsf_directory_buffer *gcsf_directory_create(void *request, size_t capacity);
int gcsf_directory_add(gcsf_directory_buffer *buffer, const char *name, uint64_t inode, uint32_t mode, int64_t next_offset);
void gcsf_directory_reply(gcsf_directory_buffer *buffer);
void gcsf_directory_destroy(gcsf_directory_buffer *buffer);

#endif
