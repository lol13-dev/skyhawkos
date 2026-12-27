skyhawkOS B001 Initrd VFS
=========================
Bundled Ring-3 Win32 PE32+ (.exe) utilities compiled with mingw-w64:
  - hello.exe   : Minimal Win32 console binary (GetStdHandle + WriteFile + ExitProcess)
  - sysinfo.exe : Exercises GetCurrentProcessId, GetTickCount64, and Ring-3 VirtualAlloc
  - sse_test.exe: Verifies SSE2 double, sqrtsd, and 128-bit __m128 across SYSCALL
  - interact.exe: Interactive ReadFile (stdin), HeapAlloc/HeapFree, and VirtualFree test
  - filetest.exe: Ring-3 Win32 CreateFileA/WriteFile/ReadFile/CloseHandle FAT32 test

Run from Raven Terminal:
  ls
  cat README.txt
  run hello.exe
  run sysinfo.exe