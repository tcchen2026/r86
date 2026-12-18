#include "magic.h"
#include "r86-tool.h"

/* The host advertises an open share, but the guest may still be starting
 * TCP/IP or may lack the Windows networking client. Keep logon and the mouse
 * independent of the redirector. No persistent mapping or saved password. */
DWORD WINAPI map_share(void *stop)
{
    HMODULE mpr, ws;
    __typeof__(&WNetGetConnectionA) get_mapping;
    __typeof__(&WNetAddConnection2A) add_mapping;
    __typeof__(&WSAStartup) start;
    __typeof__(&WSACleanup) cleanup;
    __typeof__(&socket) open_socket;
    __typeof__(&connect) probe;
    __typeof__(&closesocket) close_socket;
    WSADATA data;
    struct sockaddr_in addr = {0};
    NETRESOURCEA nr = {0};
    char remote[MAX_PATH];
    unsigned attempts = 0;

    if (!r86_present()) return 0;
    /* Sharing can also be enabled from a running VM's settings. */
    while (!(magic_call(MAGIC_VERSION, 0, 0, 0).b & MAGIC_CAP_SHARE))
        if (WaitForSingleObject(stop, 10000) != WAIT_TIMEOUT) return 0;
    mpr = LoadLibraryA("mpr.dll");
    if (!mpr)
        return 0;
    get_mapping = (void *)GetProcAddress(mpr, "WNetGetConnectionA");
    add_mapping = (void *)GetProcAddress(mpr, "WNetAddConnection2A");
    ws = LoadLibraryA("wsock32.dll");
    if (!get_mapping || !add_mapping || !ws)
        goto done;
    start = (void *)GetProcAddress(ws, "WSAStartup");
    cleanup = (void *)GetProcAddress(ws, "WSACleanup");
    open_socket = (void *)GetProcAddress(ws, "socket");
    probe = (void *)GetProcAddress(ws, "connect");
    close_socket = (void *)GetProcAddress(ws, "closesocket");
    if (!start || !cleanup || !open_socket || !probe || !close_socket)
        goto done;

    addr.sin_family = AF_INET;
    addr.sin_addr.s_addr = 0x0402000a; /* 10.0.2.4, network order on x86 */
    addr.sin_port = 139 << 8;
    nr.dwType = RESOURCETYPE_DISK;
    nr.lpLocalName = "Z:";
    nr.lpRemoteName = "\\\\10.0.2.4\\Share";
    /* TCP/IP, DHCP and the Windows redirector become ready independently.
     * Back off after logon, but keep trying on slow boots. */
    for (;;) {
        DWORD size = sizeof(remote), code;
        SOCKET s;
        int connected = 0;
        if (attempts && WaitForSingleObject(stop, attempts < 30 ? 2000 : 15000) != WAIT_TIMEOUT)
            break;
        if (attempts < 30)
            ++attempts;
        if (!(magic_call(MAGIC_VERSION, 0, 0, 0).b & MAGIC_CAP_SHARE))
            continue;
        remote[0] = 0;
        code = get_mapping(nr.lpLocalName, remote, &size);
        if (code == ERROR_CONNECTION_UNAVAIL && !remote[0])
            continue;
        if (code == NO_ERROR || code == ERROR_CONNECTION_UNAVAIL) {
            /* Accessing our disconnected drive lets Windows reconnect it.
             * Never replace another mapping or store credentials. */
            if (lstrcmpiA(remote, nr.lpRemoteName) ||
                GetFileAttributesA("Z:\\") != INVALID_FILE_ATTRIBUTES)
                break;
            continue;
        }
        if (code == ERROR_MORE_DATA)
            break;
        if (code != ERROR_NOT_CONNECTED)
            continue;
        if (GetLogicalDrives() & (1UL << 25))
            break;
        if (start(MAKEWORD(1, 1), &data))
            continue;
        s = open_socket(AF_INET, SOCK_STREAM, IPPROTO_TCP);
        if (s != INVALID_SOCKET) {
            connected = !probe(s, (const struct sockaddr *)&addr, sizeof(addr));
            close_socket(s);
        }
        if (connected && !(GetLogicalDrives() & (1UL << 25)) &&
            (magic_call(MAGIC_VERSION, 0, 0, 0).b & MAGIC_CAP_SHARE))
            code = add_mapping(&nr, "", "", 0);
        cleanup();
        if (code == NO_ERROR)
            break;
    }
done:
    if (ws) FreeLibrary(ws);
    FreeLibrary(mpr);
    return 0;
}

#ifdef R86_MAP_EXE
/* Windows 7 gives Explorer a separate drive namespace from an elevated
 * program. Run just the share mapping in the ordinary logon session. */
void start(void)
{
    HANDLE stop = CreateEventA(NULL, TRUE, FALSE, R86_MAP_STOP);
    if (!stop) ExitProcess(GetLastError());
    if (GetLastError() != ERROR_ALREADY_EXISTS) map_share(stop);
    ExitProcess(0);
}
#endif
