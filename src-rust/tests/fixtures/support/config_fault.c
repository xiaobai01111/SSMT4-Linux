// 仅对指定的测试助手和目标启用故障；不会更改真实用户的保存流程。
#define _GNU_SOURCE
#include <errno.h>
#include <limits.h>
#include <stdatomic.h>
#include <stdbool.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/stat.h>
#include <sys/syscall.h>
#include <unistd.h>

typedef struct stat FileStatus;

// 仅在加载时捕获原件，随后比较设备和 inode 而非可能复用的路径。
static const char *target;
static FileStatus original;
static size_t parent_len;
static bool existed, after;
static int fault;
// 并发同步只允许一个调用取走此次故障。
static atomic_bool fired;

static bool same_inode(const FileStatus *a, const FileStatus *b)
{
    return a->st_dev == b->st_dev && a->st_ino == b->st_ino;
}

__attribute__((constructor)) static void arm(void)
{
    const char *helper = getenv("SSMT4_TEST_CONFIG_FAULT_HELPER");
    const char *path = getenv("SSMT4_TEST_CONFIG_FAULT_TARGET");
    const char *phase = getenv("SSMT4_TEST_CONFIG_FAULT_PHASE");
    FileStatus expected, self;
    if (!helper || !path || path[0] != '/' || !phase)
        return;
    // 环境变量不足以启用故障：加载者必须是指定的助手本身。
    if (stat(helper, &expected) != 0 || stat("/proc/self/exe", &self) != 0 || !same_inode(&self, &expected))
        return;
    after = strcmp(phase, "after") == 0 || strcmp(phase, "after-ro") == 0;
    if (!after && strcmp(phase, "before") != 0 && strcmp(phase, "before-ro") != 0)
        return;
    fault = strstr(phase, "-ro") ? EROFS : EIO;
    // 目标可以尚未存在；其他原件查询错误一律不启用故障。
    existed = lstat(path, &original) == 0;
    if (!existed && errno != ENOENT)
        return;
    parent_len = strrchr(path, '/') - path;
    target = path;
}

static bool selected_sync(int fd)
{
    // 从实际描述符回查路径，不根据调用者传入的目录名猜测同步对象。
    char descriptor[64], path[PATH_MAX];
    snprintf(descriptor, sizeof(descriptor), "/proc/self/fd/%d", fd);
    ssize_t len = readlink(descriptor, path, sizeof(path) - 1);
    if (len < 0 || (size_t)len < parent_len || memcmp(path, target, parent_len) != 0)
        return false;
    path[len] = '\0';
    FileStatus current;
    if (after) {
        // 同一目录在准备期间也可能同步；只在目标名称确已指向新 inode 后注入。
        return (size_t)len == parent_len && lstat(target, &current) == 0 &&
            (!existed || !same_inode(&original, &current));
    }
    // 发布前用例只执行一次配置写入，且只匹配它所在目录的暂存文件。
    return strncmp(path + parent_len, "/.ssmt4-", 8) == 0;
}

int fsync(int fd)
{
    if (target && !atomic_load(&fired) && selected_sync(fd) && !atomic_exchange(&fired, true)) {
        errno = fault;
        return -1;
    }
    // 未命中时直接发出真实系统调用，不经过另一个预加载包装器。
    return syscall(SYS_fsync, fd);
}
