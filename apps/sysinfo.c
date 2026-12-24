#define WIN32_LEAN_AND_MEAN
#include <windows.h>
#include <stdint.h>

static char* append_str(char* dst, const char* s) {
    while (*s != '\0') {
        *dst++ = *s++;
    }
    return dst;
}

static char* append_u64(char* dst, uint64_t val) {
    char tmp[24];
    int n = 0;
    if (val == 0) {
        *dst++ = '0';
        return dst;
    }
    while (val > 0 && n < 20) {
        tmp[n++] = (char)('0' + (val % 10));
        val /= 10;
    }
    while (n > 0) {
        *dst++ = tmp[--n];
    }
    return dst;
}

static char* append_hex64(char* dst, uint64_t val) {
    static const char HEX[] = "0123456789ABCDEF";
    *dst++ = '0';
    *dst++ = 'x';
    for (int shift = 60; shift >= 0; shift -= 4) {
        *dst++ = HEX[(val >> shift) & 0xFU];
    }
    return dst;
}

void mainCRTStartup(void) {
    HANDLE out = GetStdHandle(STD_OUTPUT_HANDLE);
    DWORD pid = GetCurrentProcessId();
    ULONGLONG ticks_ms = GetTickCount64();

    // Allocate a 4 KiB RW- NX page inside this process's private CR3 via SYSCALL
    char* buf = (char*)VirtualAlloc(NULL, 4096, MEM_COMMIT | MEM_RESERVE, PAGE_READWRITE);
    if (buf == NULL) {
        const char err[] = "[sysinfo.exe] VirtualAlloc failed!\n";
        DWORD written = 0;
        WriteFile(out, err, (DWORD)(sizeof(err) - 1), &written, NULL);
        ExitProcess(1);
    }

    char* p = buf;
    p = append_str(p, "sysinfo.exe (real Win64 PE32+): PID=");
    p = append_u64(p, (uint64_t)pid);
    p = append_str(p, " | Uptime=");
    p = append_u64(p, (uint64_t)ticks_ms);
    p = append_str(p, "ms\n");
    p = append_str(p, "VirtualAlloc(4096, RW) -> ");
    p = append_hex64(p, (uint64_t)(uintptr_t)buf);
    p = append_str(p, " [private CR3 page OK]\n");

    DWORD written = 0;
    WriteFile(out, buf, (DWORD)(p - buf), &written, NULL);
    ExitProcess(0);
}