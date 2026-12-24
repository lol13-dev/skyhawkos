#define WIN32_LEAN_AND_MEAN
#include <windows.h>
#include <emmintrin.h>

static void write_str(HANDLE out, const char* s) {
    DWORD len = 0;
    while (s[len] != '\0') {
        len++;
    }
    DWORD written = 0;
    WriteFile(out, s, len, &written, NULL);
}

static void write_u64(HANDLE out, ULONGLONG val) {
    char buf[24];
    int i = 0;
    if (val == 0) {
        buf[i++] = '0';
    } else {
        while (val > 0) {
            buf[i++] = (char)('0' + (val % 10));
            val /= 10;
        }
    }
    char rev[24];
    for (int j = 0; j < i; ++j) {
        rev[j] = buf[i - 1 - j];
    }
    DWORD written = 0;
    WriteFile(out, rev, (DWORD)i, &written, NULL);
}

void mainCRTStartup(void) {
    HANDLE out = GetStdHandle(STD_OUTPUT_HANDLE);

    volatile double battery_wh = 76.0;
    volatile double target_w = 8.5;
    double hours = battery_wh / target_w;
    ULONGLONG hours_x100 = (ULONGLONG)(hours * 100.0 + 0.5);

    volatile double sq_in = 625.0;
    double sq_out = _mm_cvtsd_f64(_mm_sqrt_sd(_mm_setzero_pd(), _mm_set_sd(sq_in)));
    ULONGLONG sq_int = (ULONGLONG)(sq_out + 0.5);

    volatile float a0 = 1.5f, a1 = 2.5f, a2 = 3.5f, a3 = 4.5f;
    volatile float b0 = 2.0f, b1 = 4.0f, b2 = 2.0f, b3 = 2.0f;
    __m128 va = _mm_set_ps(a3, a2, a1, a0);
    __m128 vb = _mm_set_ps(b3, b2, b1, b0);
    __m128 prod = _mm_mul_ps(va, vb);

    ULONGLONG t_ms = GetTickCount64();

    float lanes[4];
    _mm_storeu_ps(lanes, prod);
    ULONGLONG dot = (ULONGLONG)(lanes[0] + lanes[1] + lanes[2] + lanes[3] + 0.5f);

    write_str(out, "[SSE2] Scalar double: 76.0Wh / 8.5W = ");
    write_u64(out, hours_x100 / 100);
    write_str(out, ".");
    ULONGLONG frac = hours_x100 % 100;
    if (frac < 10) {
        write_str(out, "0");
    }
    write_u64(out, frac);
    write_str(out, "h | sqrtsd(625) = ");
    write_u64(out, sq_int);
    write_str(out, "\n");

    write_str(out, "[SSE2] 128-bit __m128 dot across SYSCALL (t=");
    write_u64(out, t_ms);
    write_str(out, "ms): ");
    write_u64(out, dot);

    if (hours_x100 == 894 && sq_int == 25 && dot == 29) {
        write_str(out, " [PASS]\n");
        ExitProcess(0);
    } else {
        write_str(out, " [MISMATCH]\n");
        ExitProcess(1);
    }
}
