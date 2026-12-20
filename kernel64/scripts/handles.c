/* handles.c - open files as handles (journal entry 115, J60 and J61):
 * a descriptor is the file, not its name. handles-test.sh boots TheTaaJ
 * and runs
 *
 *   with programs handles    the checks; "handles: N checks, all passed"
 *
 * which starts handles again as a child, to be:
 *   handles write-fd N TEXT  writes TEXT on descriptor N, then exits 0 */

#include <dirent.h>
#include <errno.h>
#include <fcntl.h>
#include <spawn.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/stat.h>
#include <sys/wait.h>
#include <unistd.h>

extern char **environ;

static int checks, failures;

static void check(int held, const char *what)
{
    checks++;
    if (!held) {
        failures++;
        printf("handles: failed: %s (errno %d)\n", what, errno);
    }
}

/* The whole file `path` names into `out` (at most size - 1 bytes, and a
 * zero); its length, or -1 if it cannot be opened. */
static int contents(const char *path, char *out, int size)
{
    int fd = open(path, O_RDONLY);
    if (fd < 0)
        return -1;
    int n = (int)read(fd, out, size - 1);
    close(fd);
    out[n < 0 ? 0 : n] = 0;
    return n;
}

/* Whether the root's listing has `name` in it. */
static int listed(const char *name)
{
    DIR *dir = opendir("/");
    if (dir == NULL)
        return -1;
    int found = 0;
    struct dirent *entry;
    while ((entry = readdir(dir)) != NULL)
        found |= strcmp(entry->d_name, name) == 0;
    closedir(dir);
    return found;
}

static void follows_a_rename(void)
{
    char text[64];
    unlink("a");
    int fd = open("a", O_CREAT | O_RDWR | O_TRUNC);
    check(fd >= 0, "open a, made");
    check(write(fd, "hello", 5) == 5, "write hello");
    check(rename("a", "b") == 0, "rename a to b while open");
    check(write(fd, " world", 6) == 6, "write after the rename");
    check(contents("b", text, sizeof text) == 11 && strcmp(text, "hello world") == 0, "both writes are in b");
    check(access("a", F_OK) == -1 && errno == ENOENT, "nothing was made at the old name");

    mkdir("d", 0755);
    check(rename("b", "d/c") == 0, "rename b into a directory");
    struct stat status;
    check(fstat(fd, &status) == 0 && status.st_size == 11, "fstat asks the file, wherever it is");
    check(lseek(fd, 0, SEEK_END) == 11, "SEEK_END finds its end");
    check(ftruncate(fd, 5) == 0, "ftruncate through the descriptor");
    check(contents("d/c", text, sizeof text) == 5 && strcmp(text, "hello") == 0, "the file under its new name is cut");
    check(rename("d", "e") == 0, "rename the directory it is in");
    check(pread(fd, text, 5, 0) == 5 && memcmp(text, "hello", 5) == 0, "pread after the directory moved");
    close(fd);
    unlink("e/c");
    rmdir("e");
}

static void outlives_a_removal(void)
{
    char text[64];
    int fd = open("doomed", O_CREAT | O_RDWR | O_TRUNC);
    check(fd >= 0 && write(fd, "still here", 10) == 10, "open and write doomed");
    check(unlink("doomed") == 0, "unlink while open");
    check(access("doomed", F_OK) == -1 && errno == ENOENT, "the name is gone");
    check(pread(fd, text, 10, 0) == 10 && memcmp(text, "still here", 10) == 0, "the file is not: it reads");
    check(pwrite(fd, "!", 1, 10) == 1, "and it writes");
    struct stat status;
    check(fstat(fd, &status) == 0 && status.st_size == 11, "and fstat sees it");
    check(listed(".taaj-removed") == 0, "the place it waits in is not listed");
    int fresh = open("doomed", O_CREAT | O_EXCL | O_WRONLY);
    check(fresh >= 0, "a new file can take the name");
    close(fresh);
    check(contents("doomed", text, sizeof text) == 0, "and is a new, empty one");
    close(fd);
    check(listed(".taaj-removed") == 0 && listed("doomed") == 1, "closed: the old one is gone for good");
    unlink("doomed");
}

static void outlives_a_replacing_rename(void)
{
    char text[64];
    int out = open("x", O_CREAT | O_WRONLY | O_TRUNC);
    check(out >= 0 && write(out, "old", 3) == 3, "write x");
    close(out);
    out = open("y", O_CREAT | O_WRONLY | O_TRUNC);
    check(out >= 0 && write(out, "new", 3) == 3, "write y");
    close(out);
    int reader = open("x", O_RDONLY);
    check(reader >= 0, "open x to read");
    check(rename("y", "x") == 0, "rename y over x");
    check(read(reader, text, sizeof text) == 3 && memcmp(text, "old", 3) == 0, "the reader still has the old x");
    check(contents("x", text, sizeof text) == 3 && strcmp(text, "new") == 0, "the name has the new one");
    close(reader);
    unlink("x");
}

static void passed_to_a_child(void)
{
    char text[64];
    unlink("passed");
    unlink("moved");
    int fd = open("passed", O_CREAT | O_RDWR | O_TRUNC);
    check(fd >= 0 && write(fd, "parent ", 7) == 7, "write passed");
    check(rename("passed", "moved") == 0, "rename it before the child starts");
    posix_spawn_file_actions_t actions;
    posix_spawn_file_actions_init(&actions);
    posix_spawn_file_actions_adddup2(&actions, fd, 3);
    char *argv[] = {"handles", "write-fd", "3", "child", NULL};
    pid_t child;
    int started = posix_spawnp(&child, "handles", &actions, NULL, argv, environ) == 0;
    posix_spawn_file_actions_destroy(&actions);
    check(started, "start a child with the file as its descriptor 3");
    int status = -1;
    check(started && waitpid(child, &status, 0) == child && WIFEXITED(status) && WEXITSTATUS(status) == 0, "the child wrote and ended");
    check(contents("moved", text, sizeof text) == 12 && strcmp(text, "parent child") == 0, "its write is in the file, under its new name");
    close(fd);
    unlink("moved");
}

static void what_open_refuses(void)
{
    int fd = open("f", O_CREAT | O_WRONLY | O_TRUNC);
    check(fd >= 0, "make f");
    char byte;
    check(read(fd, &byte, 1) == -1 && errno == EBADF, "no reading what was opened to write");
    close(fd);
    fd = open("f", O_RDONLY);
    check(write(fd, "x", 1) == -1 && errno == EBADF, "no writing what was opened to read");
    check(futimens(fd, NULL) == 0, "but it may be stamped, as POSIX lets anyone who may write it");
    close(fd);
    check(open("f", O_CREAT | O_EXCL | O_WRONLY) == -1 && errno == EEXIST, "O_EXCL: it is there");
    check(open("f", O_RDONLY | O_DIRECTORY) == -1 && errno == ENOTDIR, "O_DIRECTORY on a file");
    mkdir("g", 0755);
    int plain = open("g", O_RDONLY);
    check(plain >= 0, "a directory, without O_DIRECTORY, to read (open-dir-1: as Linux)");
    if (plain >= 0)
        close(plain);
    check(open("g", O_WRONLY | O_DIRECTORY) == -1 && errno == EISDIR, "a directory, to write");
    int dir = open("g", O_RDONLY | O_DIRECTORY);
    check(dir >= 0, "a directory, with O_DIRECTORY");
    DIR *listing = fdopendir(dir);
    check(listing != NULL, "fdopendir on it");
    if (listing != NULL)
        closedir(listing);
    check(open("nothing", O_RDONLY) == -1 && errno == ENOENT, "nothing there");
    unlink("f");
    rmdir("g");
}

/* A directory opened only to read, without O_DIRECTORY, opens
 * (open-dir-1), as on Linux: POSIX's EISDIR is for opening one to write.
 * CPython's shutil.rmtree, os.fwalk and TemporaryDirectory's cleanup
 * open each directory so and walk it by the descriptor. */
static void opens_a_directory_to_read(void)
{
    mkdir("od", 0755);
    int inside = open("od/inside", O_WRONLY | O_CREAT | O_TRUNC, 0644);
    check(inside >= 0 && write(inside, "in", 2) == 2, "a file in the directory");
    if (inside >= 0)
        close(inside);
    int fd = open("od", O_RDONLY);
    check(fd >= 0, "open(directory, O_RDONLY) opens it");
    struct stat status;
    check(fstat(fd, &status) == 0 && S_ISDIR(status.st_mode), "fstat on it: a directory");
    int through = openat(fd, "inside", O_RDONLY);
    char two[3] = {0};
    check(through >= 0 && read(through, two, 2) == 2 && strcmp(two, "in") == 0, "openat relative to it reads the file in it");
    if (through >= 0)
        close(through);
    char byte;
    errno = 0;
    check(read(fd, &byte, 1) == -1 && errno == EISDIR, "reading it: EISDIR");
    errno = 0;
    check(pread(fd, &byte, 1, 0) == -1 && errno == EISDIR, "pread of it: EISDIR");
    DIR *listing = fdopendir(fd);
    int seen = 0;
    struct dirent *entry;
    while (listing != NULL && (entry = readdir(listing)) != NULL)
        seen |= strcmp(entry->d_name, "inside") == 0;
    check(listing != NULL && seen, "fdopendir on it lists the file");
    if (listing != NULL)
        closedir(listing); /* closes fd too */
    /* Through a symbolic link, the descriptor is the directory the link
     * leads to: fstat says its number, not the link's, as on Linux.
     * shutil.rmtree tells it was given a link so - lstat and fstat
     * disagree - and must then refuse, not empty what it leads to. */
    struct stat link_status, dir_status, opened_status;
    check(symlink("od", "odlink") == 0, "a link to the directory");
    int linked = open("odlink", O_RDONLY);
    check(linked >= 0 && fstat(linked, &opened_status) == 0 && S_ISDIR(opened_status.st_mode), "opened through the link: a directory");
    check(lstat("odlink", &link_status) == 0 && S_ISLNK(link_status.st_mode) && stat("od", &dir_status) == 0
              && opened_status.st_ino != link_status.st_ino && opened_status.st_ino == dir_status.st_ino,
          "fstat through the link is the directory's number, not the link's");
    through = openat(linked, "inside", O_RDONLY);
    check(through >= 0, "openat through the link's descriptor finds the file");
    if (through >= 0)
        close(through);
    if (linked >= 0)
        close(linked);
    linked = open("odlink", O_RDONLY | O_DIRECTORY);
    check(linked >= 0 && fstat(linked, &opened_status) == 0 && opened_status.st_ino == dir_status.st_ino, "with O_DIRECTORY too");
    if (linked >= 0)
        close(linked);
    unlink("odlink");
    errno = 0;
    check(open("od", O_WRONLY) == -1 && errno == EISDIR, "to write, without O_DIRECTORY: EISDIR");
    errno = 0;
    check(open("od", O_RDWR) == -1 && errno == EISDIR, "to read and write: EISDIR");
    errno = 0;
    check(open("od", O_RDONLY | O_TRUNC) == -1 && errno == EISDIR, "O_TRUNC on it: EISDIR");
    errno = 0;
    check(open("od", O_RDONLY | O_CREAT, 0644) == -1 && errno == EISDIR, "O_CREAT on it: EISDIR");
    errno = 0;
    check(open("od", O_RDONLY | O_CREAT | O_EXCL, 0644) == -1 && errno == EEXIST, "O_CREAT | O_EXCL on it: EEXIST");
    fd = open("od", O_RDONLY);
    check(fd >= 0 && close(fd) == 0, "and closed again");
    unlink("od/inside");
    check(rmdir("od") == 0, "removed by its name after");
}

int main(int argc, char **argv)
{
    if (argc == 4 && strcmp(argv[1], "write-fd") == 0) {
        int fd = atoi(argv[2]);
        size_t length = strlen(argv[3]);
        return write(fd, argv[3], length) == (ssize_t)length ? 0 : 1;
    }
    follows_a_rename();
    outlives_a_removal();
    outlives_a_replacing_rename();
    passed_to_a_child();
    what_open_refuses();
    opens_a_directory_to_read();
    if (failures == 0)
        printf("handles: %d checks, all passed\n", checks);
    else
        printf("handles: %d of %d checks failed\n", failures, checks);
    return failures != 0;
}
