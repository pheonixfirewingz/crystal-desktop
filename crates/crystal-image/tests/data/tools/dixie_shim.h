/* Stands in for vpx_codec_internal.h, whose own includes RFC 6386 does not print. */
#ifndef SHIM_H
#define SHIM_H
#include <stdint.h>
#include <stddef.h>
#include <stdlib.h>
#include <string.h>
#include <stdio.h>
#include <stdarg.h>
#include <setjmp.h>
#include "vpx_image.h"
typedef enum { VPX_CODEC_OK, VPX_CODEC_ERROR, VPX_CODEC_MEM_ERROR, VPX_CODEC_ABI_MISMATCH, VPX_CODEC_INCAPABLE, VPX_CODEC_UNSUP_BITSTREAM, VPX_CODEC_UNSUP_FEATURE, VPX_CODEC_CORRUPT_FRAME, VPX_CODEC_INVALID_PARAM } vpx_codec_err_t;
struct vpx_internal_error_info { vpx_codec_err_t error_code; int has_detail; char detail[80]; int setjmp; jmp_buf jmp; };
static void __attribute__((unused)) vpx_internal_error(struct vpx_internal_error_info *i, vpx_codec_err_t e, const char *f, ...) {
 va_list ap; i->error_code=e; if(f){va_start(ap,f);vfprintf(stderr,f,ap);va_end(ap);fputc('\n',stderr);} if(i->setjmp) longjmp(i->jmp,i->error_code); exit(3);}
#endif
