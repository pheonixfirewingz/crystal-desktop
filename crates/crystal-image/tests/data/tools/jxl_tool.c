/* Makes JPEG XL files that cjxl has no options for, and reads any with libjxl.
 *
 *   jxl_tool make OUT < script    One command per line:
 *     info W H bits exponent channels orientation original_profile
 *     alpha bits premultiplied
 *     extra type bits [r g b solidity]     (after alpha)
 *     animation numerator denominator loops
 *     intrinsic W H
 *     color space white primaries transfer gamma
 *     icc FILE
 *     nits N
 *     container
 *     frame W H type FILE lossless distance duration x y blend source save
 *           key=value ... (JxlEncoderFrameSettingId numbers; 1000+ sets the
 *           blend mode of extra channel key-1000)
 *       FILE holds the interleaved samples of the colours and alpha, then a
 *       plane for each other channel. Type is 8, 16 or 32 (float).
 *   jxl_tool read IN OUT          Frames as shown: width, height, ticks, then
 *     float RGBA in sRGB, not premultiplied. Prints width, height, numerator,
 *     denominator, loops and orientation.
 *   jxl_tool layers IN            Counts the frames without merging them.
 */
#include <jxl/decode.h>
#include <jxl/encode.h>
#include <jxl/cms.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

#define CHECK(call) do { if ((call) != 0) { fprintf(stderr, "%s:%d: %s\n", __FILE__, __LINE__, #call); exit(1); } } while (0)

static unsigned char *load(const char *path, size_t *size) {
  FILE *f = fopen(path, "rb");
  if (!f) { perror(path); exit(1); }
  fseek(f, 0, SEEK_END);
  *size = ftell(f);
  rewind(f);
  unsigned char *data = malloc(*size + 1);
  if (fread(data, 1, *size, f) != *size) exit(1);
  fclose(f);
  return data;
}

static int make(const char *out) {
  JxlEncoder *enc = JxlEncoderCreate(NULL);
  JxlEncoderSetCms(enc, *JxlGetDefaultCms());
  JxlEncoderAllowExpertOptions(enc);
  JxlBasicInfo info;
  JxlEncoderInitBasicInfo(&info);
  JxlExtraChannelInfo extra[8];
  JxlColorEncoding color;
  JxlColorEncodingSetToSRGB(&color, 0);
  char line[4096], file[1024];
  unsigned char *icc = NULL;
  size_t icc_size = 0;
  int extras = 0, started = 0;
  while (fgets(line, sizeof line, stdin)) {
    int a, b, c, d, e, f, g, n;
    float v[5];
    if (sscanf(line, "info %d %d %d %d %d %d %d", &a, &b, &c, &d, &e, &f, &g) == 7) {
      info.xsize = a; info.ysize = b; info.bits_per_sample = c; info.exponent_bits_per_sample = d;
      info.num_color_channels = e; info.orientation = f; info.uses_original_profile = g;
      JxlColorEncodingSetToSRGB(&color, e == 1);
    } else if (sscanf(line, "alpha %d %d", &a, &b) == 2) {
      info.alpha_bits = a; info.alpha_premultiplied = b;
      JxlEncoderInitExtraChannelInfo(JXL_CHANNEL_ALPHA, &extra[extras]);
      extra[extras].bits_per_sample = a; extra[extras].alpha_premultiplied = b;
      extras++;
    } else if ((n = sscanf(line, "extra %d %d %f %f %f %f", &a, &b, v, v + 1, v + 2, v + 3)) >= 2) {
      JxlEncoderInitExtraChannelInfo(a, &extra[extras]);
      extra[extras].bits_per_sample = b;
      if (n == 6) memcpy(extra[extras].spot_color, v, 16);
      extras++;
    } else if (sscanf(line, "animation %d %d %d", &a, &b, &c) == 3) {
      info.have_animation = 1; info.animation.tps_numerator = a;
      info.animation.tps_denominator = b; info.animation.num_loops = c;
    } else if (sscanf(line, "intrinsic %d %d", &a, &b) == 2) {
      info.intrinsic_xsize = a; info.intrinsic_ysize = b;
    } else if (sscanf(line, "color %d %d %d %d %f", &a, &b, &c, &d, v) == 5) {
      color.color_space = a; color.white_point = b; color.primaries = c;
      color.transfer_function = d; color.gamma = v[0];
    } else if (!strncmp(line, "custom_color ", 13)) {
      double wx, wy, rx, ry, gx, gy, bx, by;
      if (sscanf(line + 13, "%lf %lf %lf %lf %lf %lf %lf %lf %d", &wx, &wy, &rx, &ry, &gx, &gy, &bx, &by, &d) != 9) {
        fprintf(stderr, "? %s", line); return 1;
      }
      color.color_space = JXL_COLOR_SPACE_RGB;
      color.white_point = JXL_WHITE_POINT_CUSTOM;
      color.white_point_xy[0] = wx; color.white_point_xy[1] = wy;
      color.primaries = JXL_PRIMARIES_CUSTOM;
      color.primaries_red_xy[0] = rx; color.primaries_red_xy[1] = ry;
      color.primaries_green_xy[0] = gx; color.primaries_green_xy[1] = gy;
      color.primaries_blue_xy[0] = bx; color.primaries_blue_xy[1] = by;
      color.transfer_function = d;
    } else if (sscanf(line, "icc %1000s", file) == 1) {
      icc = load(file, &icc_size);
    } else if (sscanf(line, "nits %f", v) == 1) {
      info.intensity_target = v[0];
    } else if (!strncmp(line, "container", 9)) {
      CHECK(JxlEncoderUseContainer(enc, 1));
    } else if (!strncmp(line, "frame ", 6)) {
      int w, h, type, lossless, duration, x, y, blend, source, save, used;
      float distance;
      if (sscanf(line, "frame %d %d %d %1000s %d %f %d %d %d %d %d %d%n", &w, &h, &type, file, &lossless,
                 &distance, &duration, &x, &y, &blend, &source, &save, &used) != 12) { fprintf(stderr, "? %s", line); return 1; }
      if (!started++) {
        info.num_extra_channels = extras;
        CHECK(JxlEncoderSetCodestreamLevel(enc, 10));
        CHECK(JxlEncoderSetBasicInfo(enc, &info));
        for (int i = 0; i < extras; i++) CHECK(JxlEncoderSetExtraChannelInfo(enc, i, &extra[i]));
        if (icc) CHECK(JxlEncoderSetICCProfile(enc, icc, icc_size));
        else CHECK(JxlEncoderSetColorEncoding(enc, &color));
      }
      JxlEncoderFrameSettings *s = JxlEncoderFrameSettingsCreate(enc, NULL);
      CHECK(JxlEncoderSetFrameLossless(s, lossless));
      if (!lossless) {
        CHECK(JxlEncoderSetFrameDistance(s, distance));
        for (int i = 0; i < extras; i++) CHECK(JxlEncoderSetExtraChannelDistance(s, i, distance));
      }
      JxlFrameHeader head;
      JxlEncoderInitFrameHeader(&head);
      head.duration = duration;
      head.layer_info.have_crop = x || y || w != (int)info.xsize || h != (int)info.ysize;
      head.layer_info.crop_x0 = x; head.layer_info.crop_y0 = y;
      head.layer_info.xsize = w; head.layer_info.ysize = h;
      head.layer_info.blend_info.blendmode = blend; head.layer_info.blend_info.source = source;
      head.layer_info.save_as_reference = save;
      CHECK(JxlEncoderSetFrameHeader(s, &head));
      int modes[8];
      for (int i = 0; i < 8; i++) modes[i] = blend;
      int key, value, step;
      for (char *p = line + used; sscanf(p, " %d=%d%n", &key, &value, &step) == 2; p += step) {
        if (key >= 1000) modes[key - 1000] = value;
        else CHECK(JxlEncoderFrameSettingsSetOption(s, key, value));
      }
      for (int i = 0; i < extras; i++) {
        JxlBlendInfo b;
        JxlEncoderInitBlendInfo(&b);
        b.blendmode = modes[i]; b.source = source;
        CHECK(JxlEncoderSetExtraChannelBlendInfo(s, i, &b));
      }
      size_t size;
      unsigned char *samples = load(file, &size);
      int channels = info.num_color_channels + (info.alpha_bits > 0), bytes = type / 8;
      JxlPixelFormat format = {channels, type == 8 ? JXL_TYPE_UINT8 : type == 16 ? JXL_TYPE_UINT16 : JXL_TYPE_FLOAT, JXL_LITTLE_ENDIAN, 0};
      JxlBitDepth depth = {JXL_BIT_DEPTH_FROM_CODESTREAM, 0, 0};
      if (type != 32) CHECK(JxlEncoderSetFrameBitDepth(s, &depth));
      size_t plane = (size_t)w * h * bytes, at = plane * channels;
      CHECK(JxlEncoderAddImageFrame(s, &format, samples, at));
      format.num_channels = 1;
      for (int i = info.alpha_bits > 0; i < extras; i++, at += plane)
        CHECK(JxlEncoderSetExtraChannelBuffer(s, &format, samples + at, plane, i));
      if (at != size) { fprintf(stderr, "%s: size\n", file); return 1; }
      free(samples);
    } else if (line[0] != '\n') { fprintf(stderr, "? %s", line); return 1; }
  }
  JxlEncoderCloseInput(enc);
  FILE *f = fopen(out, "wb");
  unsigned char buffer[65536];
  JxlEncoderStatus status;
  do {
    unsigned char *next = buffer;
    size_t left = sizeof buffer;
    status = JxlEncoderProcessOutput(enc, &next, &left);
    fwrite(buffer, 1, next - buffer, f);
  } while (status == JXL_ENC_NEED_MORE_OUTPUT);
  fclose(f);
  if (status != JXL_ENC_SUCCESS) { fprintf(stderr, "encoder error %d\n", JxlEncoderGetError(enc)); return 1; }
  return 0;
}

static int read_file(const char *in, const char *out) {
  size_t size;
  unsigned char *data = load(in, &size);
  JxlDecoder *dec = JxlDecoderCreate(NULL);
  CHECK(JxlDecoderSetCms(dec, *JxlGetDefaultCms()));
  CHECK(JxlDecoderSetUnpremultiplyAlpha(dec, 1));
  if (!out) CHECK(JxlDecoderSetCoalescing(dec, 0));
  CHECK(JxlDecoderSubscribeEvents(dec, JXL_DEC_BASIC_INFO | JXL_DEC_COLOR_ENCODING | JXL_DEC_FRAME | JXL_DEC_FULL_IMAGE));
  CHECK(JxlDecoderSetInput(dec, data, size));
  JxlDecoderCloseInput(dec);
  FILE *f = out ? fopen(out, "wb") : NULL;
  JxlBasicInfo info;
  JxlFrameHeader head;
  JxlPixelFormat format = {4, JXL_TYPE_FLOAT, JXL_LITTLE_ENDIAN, 0};
  float *pixels = NULL;
  size_t bytes = 0;
  int frames = 0;
  for (;;) {
    JxlDecoderStatus status = JxlDecoderProcessInput(dec);
    if (status == JXL_DEC_BASIC_INFO) {
      CHECK(JxlDecoderGetBasicInfo(dec, &info));
    } else if (status == JXL_DEC_COLOR_ENCODING) {
      JxlColorEncoding srgb;
      JxlColorEncodingSetToSRGB(&srgb, 0);
      if (info.num_color_channels == 1) srgb.color_space = JXL_COLOR_SPACE_GRAY;
      CHECK(JxlDecoderSetOutputColorProfile(dec, &srgb, NULL, 0));
    } else if (status == JXL_DEC_FRAME) {
      CHECK(JxlDecoderGetFrameHeader(dec, &head));
    } else if (status == JXL_DEC_NEED_IMAGE_OUT_BUFFER) {
      CHECK(JxlDecoderImageOutBufferSize(dec, &format, &bytes));
      pixels = realloc(pixels, bytes);
      CHECK(JxlDecoderSetImageOutBuffer(dec, &format, pixels, bytes));
    } else if (status == JXL_DEC_FULL_IMAGE) {
      frames++;
      if (!f) continue;
      unsigned header[3] = {info.xsize, info.ysize, head.duration};
      if (bytes != (size_t)info.xsize * info.ysize * 16) return 1;
      fwrite(header, 4, 3, f);
      fwrite(pixels, 1, bytes, f);
    } else if (status == JXL_DEC_SUCCESS) {
      break;
    } else { fprintf(stderr, "%s: decoder status %d\n", in, status); return 1; }
  }
  if (f) {
    fclose(f);
    printf("%u %u %u %u %u %d\n", info.xsize, info.ysize, info.animation.tps_numerator, info.animation.tps_denominator, info.animation.num_loops, info.orientation);
  } else printf("%d\n", frames);
  return 0;
}

int main(int argc, char **argv) {
  if (argc == 3 && !strcmp(argv[1], "make")) return make(argv[2]);
  if (argc == 4 && !strcmp(argv[1], "read")) return read_file(argv[2], argv[3]);
  if (argc == 3 && !strcmp(argv[1], "layers")) return read_file(argv[2], NULL);
  return 2;
}
