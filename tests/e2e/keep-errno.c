// intercom#151: preloaded into Playwright's WebKit on Linux. WebKit pauses a thread with SIGUSR1,
// and its handler waits in sigsuspend, which always leaves errno = EINTR. libwebrtc's number parser
// (errno = 0, strtoull, errno == 0?) then refuses a good number, the browser's own ICE candidate
// "does not parse", and RTCIceCandidate::create kills the page's process over it. In the newest
// WebKit too (Playwright 1.66.1). Apple's systems pause a thread without a signal.
#include <dlfcn.h>
#include <errno.h>
#include <signal.h>

static int (*real)(const sigset_t *);

// Looked up at the start: dlsym is not safe in a signal handler.
__attribute__((constructor)) static void look_up(void)
{
    real = (int (*)(const sigset_t *))dlsym(RTLD_NEXT, "sigsuspend");
}

int sigsuspend(const sigset_t *mask)
{
    int before = errno;
    int result = real(mask);
    errno = before;
    return result;
}
