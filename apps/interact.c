#define WIN32_LEAN_AND_MEAN
#include <stdint.h>
#include <windows.h>

static void write_str(HANDLE out, const char* s) {
    DWORD len = 0;
    while (s[len] != '\0') {
        len++;
    }
    DWORD written = 0;
    WriteFile(out, s, len, &written, NULL);
}

static void write_hex64(HANDLE out, uint64_t val) {
    static const char HEX[] = "0123456789ABCDEF";
    char buf[18];
    buf[0] = '0';
    buf[1] = 'x';
    for (int i = 0; i < 16; ++i) {
        int shift = (15 - i) * 4;
        buf[2 + i] = HEX[(val >> shift) & 0xFU];
    }
    DWORD written = 0;
    WriteFile(out, buf, 18, &written, NULL);
}

void mainCRTStartup(void) {
    HANDLE in = GetStdHandle(STD_INPUT_HANDLE);
    HANDLE out = GetStdHandle(STD_OUTPUT_HANDLE);
    HANDLE heap = GetProcessHeap();

    write_str(out, "[INTERACT] Enter your name (or press Esc): ");
    char name[64];
    DWORD read_n = 0;
    if (!ReadFile(in, name, (DWORD)(sizeof(name) - 1), &read_n, NULL)) {
        write_str(out, "[FAIL] ReadFile returned FALSE\n");
        ExitProcess(1);
    }
    while (read_n > 0 && (name[read_n - 1] == '\n' || name[read_n - 1] == '\r')) {
        read_n--;
    }
    name[read_n] = '\0';

    char* p1 = (char*)HeapAlloc(heap, HEAP_ZERO_MEMORY, 128);
    if (p1 == NULL || (((uintptr_t)p1) & 15U) != 0U) {
        write_str(out, "[FAIL] HeapAlloc(128) failed or misaligned\n");
        ExitProcess(2);
    }
    for (int i = 0; i < 128; ++i) {
        p1[i] = 0x5A;
    }
    if (!HeapFree(heap, 0, p1)) {
        write_str(out, "[FAIL] HeapFree(p1) failed\n");
        ExitProcess(3);
    }

    char* p2 = (char*)HeapAlloc(heap, HEAP_ZERO_MEMORY, 64);
    if (p2 == NULL) {
        write_str(out, "[FAIL] Second HeapAlloc(64) failed\n");
        ExitProcess(4);
    }
    int zero_ok = 1;
    for (int i = 0; i < 64; ++i) {
        if (p2[i] != 0) {
            zero_ok = 0;
            break;
        }
    }
    int reused = (p2 == p1);
    HeapFree(heap, 0, p2);

    char* vp = (char*)VirtualAlloc(NULL, 8192, MEM_COMMIT | MEM_RESERVE, PAGE_READWRITE);
    if (vp == NULL) {
        write_str(out, "[FAIL] VirtualAlloc(8192) failed\n");
        ExitProcess(5);
    }
    vp[0] = 'S';
    vp[4096] = 'H';
    int vfree_ok = (VirtualFree(vp, 0, MEM_RELEASE) != 0);

    write_str(out, "Hello, ");
    if (read_n > 0) {
        write_str(out, name);
    } else {
        write_str(out, "skyhawk pilot");
    }
    write_str(out, "! (from interactive Ring-3 Win64 .exe)\n");

    write_str(out, "[HEAP] p1=");
    write_hex64(out, (uint64_t)(uintptr_t)p1);
    write_str(out, reused ? " reuse=OK" : " reuse=NEW");
    write_str(out, zero_ok ? " zero=OK" : " zero=FAIL");
    write_str(out, " | [VFREE] ");
    write_hex64(out, (uint64_t)(uintptr_t)vp);
    write_str(out, vfree_ok ? " freed=OK\n" : " freed=FAIL\n");

    if (reused && zero_ok && vfree_ok) {
        ExitProcess(0);
    }
    ExitProcess(6);
}
