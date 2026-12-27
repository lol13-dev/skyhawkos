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

void mainCRTStartup(void) {
    HANDLE out = GetStdHandle(STD_OUTPUT_HANDLE);
    const char* path = "C:\\APPNOTE.TXT";
    const char* payload = "skyhawkOS B001 Ring-3 Win32 CreateFileA -> FAT32 OK!\n";

    DWORD payload_len = 0;
    while (payload[payload_len] != '\0') {
        payload_len++;
    }

    HANDLE wf = CreateFileA(
        path,
        GENERIC_WRITE,
        0,
        NULL,
        CREATE_ALWAYS,
        FILE_ATTRIBUTE_NORMAL,
        NULL
    );
    if (wf == INVALID_HANDLE_VALUE) {
        write_str(out, "[FAIL] CreateFileA(CREATE_ALWAYS) failed\n");
        ExitProcess(1);
    }

    DWORD written = 0;
    if (!WriteFile(wf, payload, payload_len, &written, NULL) || written != payload_len) {
        write_str(out, "[FAIL] WriteFile to /disk/APPNOTE.TXT failed\n");
        CloseHandle(wf);
        ExitProcess(2);
    }
    if (!CloseHandle(wf)) {
        write_str(out, "[FAIL] CloseHandle(write) failed\n");
        ExitProcess(3);
    }

    HANDLE rf = CreateFileA(
        path,
        GENERIC_READ,
        0,
        NULL,
        OPEN_EXISTING,
        FILE_ATTRIBUTE_NORMAL,
        NULL
    );
    if (rf == INVALID_HANDLE_VALUE) {
        write_str(out, "[FAIL] CreateFileA(OPEN_EXISTING) failed\n");
        ExitProcess(4);
    }

    DWORD fsize = GetFileSize(rf, NULL);
    char buf[128];
    DWORD read_n = 0;
    if (fsize != payload_len || !ReadFile(rf, buf, sizeof(buf) - 1, &read_n, NULL) || read_n != payload_len) {
        write_str(out, "[FAIL] GetFileSize/ReadFile length mismatch\n");
        CloseHandle(rf);
        ExitProcess(5);
    }
    CloseHandle(rf);

    buf[read_n] = '\0';
    for (DWORD i = 0; i < payload_len; ++i) {
        if (buf[i] != payload[i]) {
            write_str(out, "[FAIL] Read-back content mismatch\n");
            ExitProcess(6);
        }
    }

    write_str(out, "[FILE ] Read back from /disk/APPNOTE.TXT: ");
    write_str(out, buf);
    write_str(out, "[PASS ] Win32 CreateFileA/WriteFile/GetFileSize/ReadFile/CloseHandle OK!\n");
    ExitProcess(0);
}
