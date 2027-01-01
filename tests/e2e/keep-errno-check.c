// intercom#151: a thread paused the way WebKit on Linux pauses one (WTF's ThreadingPOSIX.cpp: a
// SIGUSR1 handler that waits in sigsuspend). Exit 0 when the paused thread's errno survives it.
#include <errno.h>
#include <signal.h>
#include <stdio.h>
#include <unistd.h>

static void paused(int sig)
{
    static volatile sig_atomic_t inside;
    if (inside)
        return; // the signal that ends the pause
    inside = 1;
    sigset_t all;
    sigfillset(&all);
    sigdelset(&all, sig);
    kill(getpid(), sig); // stays pending until sigsuspend lets it in
    sigsuspend(&all);
    inside = 0;
}

int main(void)
{
    struct sigaction action = { .sa_handler = paused, .sa_flags = SA_RESTART };
    sigemptyset(&action.sa_mask);
    sigaddset(&action.sa_mask, SIGUSR1);
    if (sigaction(SIGUSR1, &action, NULL))
        return 2;
    errno = 0;
    raise(SIGUSR1);
    int after = errno;
    printf("errno after the pause: %d\n", after);
    return after ? 1 : 0;
}
