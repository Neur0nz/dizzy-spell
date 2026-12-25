// What Tesseract's cmake would find out, as build.rs has it: no legacy engine, no windows for
// debugging, and no library but Leptonica.
#pragma once
#define PACKAGE_VERSION "5.5.6"
#define GRAPHICS_DISABLED 1
#define FAST_FLOAT 1
#define DISABLED_LEGACY_ENGINE 1
#if defined(__x86_64__) || defined(_M_X64)
#define HAVE_AVX 1
#define HAVE_AVX2 1
#define HAVE_AVX512F 1
#define HAVE_AVX512VNNI 1
#define HAVE_FMA 1
#define HAVE_SSE4_1 1
#elif defined(__aarch64__) || defined(_M_ARM64)
#define HAVE_NEON 1
#endif
