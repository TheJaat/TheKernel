/* wakestress.c - what ctest does with each test it runs, many times over
 * (wake-lost-1; TheJat-WSL's mailbox posts 37 and 38): a single-threaded
 * parent catches SIGCHLD with a handler that writes a byte to a pipe of
 * its own (libuv's signal pipe), starts a child whose standard output is
 * another pipe, and waits in poll() on the two until the child's output
 * has ended and the handler has told it - then waitpid(WNOHANG) must find
 * the child. Each child prints a line and ends at once, so its end, its
 * pipe's closing and its SIGCHLD come together while the parent sleeps
 * in poll, as ctest's did when it hung (about 1 child in 247).
 *
 *   wakestress N    N children, one after the other; a line every 250
 *                   ("wakestress: 250 children"), and at the end
 *                   "wakestress: N children, all reaped"
 *   wakestress child   what each child runs: one line, then exit
 *
 * A lost wake-up leaves the parent in poll for ever: no more lines.
 */
#include <errno.h>
#include <limits.h>
#include <poll.h>
#include <signal.h>
#include <spawn.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/wait.h>
#include <unistd.h>

static int signal_pipe[2];

static void on_child(int signal)
{
    char byte = (char)signal;
    int saved = errno;
    (void)!write(signal_pipe[1], &byte, 1);
    errno = saved;
}

static int one_child(int n)
{
    int out[2];
    if (pipe(out) != 0) {
        printf("wakestress: failed: pipe, child %d\n", n);
        return 1;
    }
    posix_spawn_file_actions_t actions;
    posix_spawn_file_actions_init(&actions);
    posix_spawn_file_actions_adddup2(&actions, out[1], 1);
    char *argv[] = {"wakestress", "child", NULL};
    pid_t child;
    int code = posix_spawnp(&child, "wakestress", &actions, NULL, argv, NULL);
    posix_spawn_file_actions_destroy(&actions);
    close(out[1]);
    if (code != 0) {
        printf("wakestress: failed: spawn %d, child %d\n", code, n);
        return 1;
    }
    int ended = 0, reaped = 0, missed = 0;
    char buffer[256];
    while (!ended || !reaped) {
        struct pollfd fds[2] = {{signal_pipe[0], POLLIN, 0}, {out[0], POLLIN, 0}};
        /* libuv's "for ever": INT_MAX milliseconds, a deadline - as ctest. */
        /* A SIGCHLD whose WNOHANG found nothing (`missed`): looked at
         * again in two seconds, and said - mailbox 38's gap, told apart
         * from 37's, where nothing at all comes. */
        int ready = poll(fds, ended ? 1 : 2, missed ? 2000 : INT_MAX);
        if (ready == 0 && missed) {
            printf("wakestress: SIGCHLD came but waitpid(WNOHANG) found no child (the gap of mailbox 38), child %d\n", n);
            if (waitpid(child, NULL, WNOHANG) == child)
                reaped = 1;
            continue;
        }
        if (ready < 0) {
            if (errno == EINTR)
                continue;
            printf("wakestress: failed: poll errno %d, child %d\n", errno, n);
            return 1;
        }
        if (!ended && (fds[1].revents & (POLLIN | POLLHUP))) {
            ssize_t got = read(out[0], buffer, sizeof buffer);
            if (got <= 0)
                ended = 1;
        }
        if (fds[0].revents & POLLIN) {
            (void)!read(signal_pipe[0], buffer, sizeof buffer);
            int status;
            pid_t found = waitpid(child, &status, WNOHANG);
            if (found == child)
                reaped = 1;
            else if (found != 0) {
                printf("wakestress: failed: waitpid %d errno %d, child %d\n", (int)found, errno, n);
                return 1;
            }
            else
                missed = 1; /* the SIGCHLD came, the child not there to reap */
        }
    }
    close(out[0]);
    return 0;
}

int main(int argc, char **argv)
{
    if (argc > 1 && strcmp(argv[1], "child") == 0) {
        printf("child here\n");
        return 0;
    }
    int count = argc > 1 ? atoi(argv[1]) : 1000;
    if (pipe(signal_pipe) != 0) {
        printf("wakestress: failed: the signal pipe\n");
        return 1;
    }
    struct sigaction action;
    memset(&action, 0, sizeof action);
    action.sa_handler = on_child;
    sigemptyset(&action.sa_mask);
    sigaction(SIGCHLD, &action, NULL);
    for (int n = 1; n <= count; n++) {
        if (one_child(n) != 0)
            return 1;
        if (n % 250 == 0)
            printf("wakestress: %d children\n", n);
    }
    printf("wakestress: %d children, all reaped\n", count);
    return 0;
}
