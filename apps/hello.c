#define WIN32_LEAN_AND_MEAN
#include <windows.h>

void mainCRTStartup(void) {
    HANDLE out = GetStdHandle (STD_OUTPUT_HANDLE);
    const char msg[] = "Hello from real mingw-w64 hello.exe running in isolated ring-3 CR3!\n";
    DWORD written = 0;
    WriteFile(out, msg, (DWORD)(sizeof(msg) - 1), &written, NULL);
    ExitProcess(0);
}