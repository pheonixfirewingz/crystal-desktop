/* Runs the reference decoder printed in RFC 6386 section 20 on one VP8 key
 * frame (no RIFF wrapper) and writes the cropped I420 picture. Prints how
 * often each prediction mode and segment occurred, so that ../generate.py can
 * check that the fixtures cover them all. */
#include "dixie.h"

int main(int argc, char **argv) {
    static struct vp8_decoder_ctx ctx;
    FILE *f = fopen(argv[1], "rb");
    fseek(f, 0, SEEK_END);
    long size = ftell(f);
    rewind(f);
    /* The reference bool decoder may peek past the end. */
    unsigned char *data = calloc(size + 64, 1);
    if (fread(data, 1, size, f) != (size_t)size) return 2;
    fclose(f);
    vp8_dixie_decode_init(&ctx);
    if (vp8_dixie_decode_frame(&ctx, data, size)) return 3;
    vpx_image_t *img = &ctx.ref_frames[LAST_FRAME]->img;
    f = fopen(argv[2], "wb");
    for (int p = 0; p < 3; p++) {
        unsigned w = p ? (ctx.frame_hdr.kf.w + 1) / 2 : ctx.frame_hdr.kf.w;
        unsigned h = p ? (ctx.frame_hdr.kf.h + 1) / 2 : ctx.frame_hdr.kf.h;
        for (unsigned r = 0; r < h; r++) fwrite(img->planes[p] + r * img->stride[p], 1, w, f);
    }
    fclose(f);
    int y[5] = {0}, uv[4] = {0}, b[10] = {0}, seg[4] = {0}, skip[2] = {0};
    for (unsigned r = 0; r < ctx.mb_rows; r++)
        for (unsigned c = 0; c < ctx.mb_cols; c++) {
            struct mb_info *m = &ctx.mb_info_rows[r][c];
            y[m->base.y_mode]++;
            uv[m->base.uv_mode]++;
            seg[m->base.segment_id]++;
            skip[m->base.skip_coeff]++;
            if (m->base.y_mode == B_PRED)
                for (int i = 0; i < 16; i++) b[m->split.modes[i]]++;
        }
    printf("{\"y\":[%d,%d,%d,%d,%d],\"uv\":[%d,%d,%d,%d],\"seg\":[%d,%d,%d,%d],\"skip\":[%d,%d],\"b\":[",
           y[0], y[1], y[2], y[3], y[4], uv[0], uv[1], uv[2], uv[3], seg[0], seg[1], seg[2], seg[3],
           skip[0], skip[1]);
    for (int i = 0; i < 10; i++) printf("%d%s", b[i], i < 9 ? "," : "]}\n");
    return 0;
}
