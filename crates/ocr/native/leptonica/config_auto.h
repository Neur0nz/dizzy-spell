/* What Leptonica's cmake would find out: no library for pictures. It is given pixels, and reads and
 * writes no file. */
#pragma once
#ifndef _WIN32
#define HAVE_FMEMOPEN 1
#endif
