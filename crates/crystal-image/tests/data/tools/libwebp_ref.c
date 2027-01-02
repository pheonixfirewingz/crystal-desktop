/* Reference encoder and decoder built on the system libwebp, used only by
 * ../generate.py. Raw pictures are RGBA, 8 bits a channel, not premultiplied.
 *
 *   libwebp_ref enc WIDTH HEIGHT in.rgba out.webp [option=value ...]
 *   libwebp_ref rgba in.webp out.rgba     (default fancy upsampling)
 *   libwebp_ref yuv in.webp out.yuv       (cropped I420)
 *   libwebp_ref anim in.webp out.rgba     (every composited frame)
 */
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <webp/decode.h>
#include <webp/demux.h>
#include <webp/encode.h>

static uint8_t *load(const char *path, size_t *size) {
    FILE *f = fopen(path, "rb");
    if (!f) exit(2);
    fseek(f, 0, SEEK_END);
    *size = ftell(f);
    rewind(f);
    uint8_t *data = malloc(*size + 1);
    if (fread(data, 1, *size, f) != *size) exit(2);
    fclose(f);
    return data;
}

static void save(const char *path, const void *data, size_t size) {
    FILE *f = fopen(path, "wb");
    if (!f || fwrite(data, 1, size, f) != size) exit(2);
    fclose(f);
}

static void set(WebPConfig *c, const char *arg) {
    const char *eq = strchr(arg, '=');
    if (!eq) exit(2);
    size_t n = eq - arg;
    double v = atof(eq + 1);
#define FIELD(name) if (n == strlen(#name) && !strncmp(arg, #name, n)) { c->name = v; return; }
    FIELD(lossless) FIELD(quality) FIELD(method) FIELD(segments) FIELD(sns_strength)
    FIELD(filter_strength) FIELD(filter_sharpness) FIELD(filter_type) FIELD(autofilter)
    FIELD(alpha_compression) FIELD(alpha_filtering) FIELD(alpha_quality) FIELD(pass)
    FIELD(preprocessing) FIELD(partitions) FIELD(exact) FIELD(near_lossless)
    fprintf(stderr, "unknown option %s\n", arg);
    exit(2);
}

int main(int argc, char **argv) {
    size_t size;
    if (argc >= 6 && !strcmp(argv[1], "enc")) {
        WebPConfig config;
        WebPPicture pic;
        WebPMemoryWriter writer;
        if (!WebPConfigInit(&config) || !WebPPictureInit(&pic)) return 2;
        for (int i = 6; i < argc; i++) set(&config, argv[i]);
        if (!WebPValidateConfig(&config)) return 2;
        pic.width = atoi(argv[2]);
        pic.height = atoi(argv[3]);
        pic.use_argb = config.lossless;
        uint8_t *rgba = load(argv[4], &size);
        if (size != (size_t)pic.width * pic.height * 4) return 2;
        if (!WebPPictureImportRGBA(&pic, rgba, pic.width * 4)) return 2;
        WebPMemoryWriterInit(&writer);
        pic.writer = WebPMemoryWrite;
        pic.custom_ptr = &writer;
        if (!WebPEncode(&config, &pic)) return 3;
        save(argv[5], writer.mem, writer.size);
        return 0;
    }
    if (argc != 4) return 2;
    uint8_t *data = load(argv[2], &size);
    int w, h;
    if (!strcmp(argv[1], "rgba")) {
        uint8_t *out = WebPDecodeRGBA(data, size, &w, &h);
        if (!out) return 3;
        save(argv[3], out, (size_t)w * h * 4);
        printf("%d %d\n", w, h);
    } else if (!strcmp(argv[1], "yuv")) {
        uint8_t *u, *v;
        int stride, uv_stride;
        uint8_t *y = WebPDecodeYUV(data, size, &w, &h, &u, &v, &stride, &uv_stride);
        if (!y) return 3;
        FILE *f = fopen(argv[3], "wb");
        for (int r = 0; r < h; r++) fwrite(y + r * stride, 1, w, f);
        for (int r = 0; r < (h + 1) / 2; r++) fwrite(u + r * uv_stride, 1, (w + 1) / 2, f);
        for (int r = 0; r < (h + 1) / 2; r++) fwrite(v + r * uv_stride, 1, (w + 1) / 2, f);
        fclose(f);
        printf("%d %d\n", w, h);
    } else if (!strcmp(argv[1], "anim")) {
        WebPData webp = {data, size};
        WebPAnimDecoder *dec = WebPAnimDecoderNew(&webp, NULL);
        WebPAnimInfo info;
        if (!dec || !WebPAnimDecoderGetInfo(dec, &info)) return 3;
        FILE *f = fopen(argv[3], "wb");
        printf("%u %u %u %u\n", info.canvas_width, info.canvas_height, info.frame_count, info.loop_count);
        while (WebPAnimDecoderHasMoreFrames(dec)) {
            uint8_t *frame;
            int timestamp;
            if (!WebPAnimDecoderGetNext(dec, &frame, &timestamp)) return 3;
            fwrite(frame, 4, (size_t)info.canvas_width * info.canvas_height, f);
            printf("%d\n", timestamp);
        }
        fclose(f);
    } else {
        return 2;
    }
    return 0;
}
