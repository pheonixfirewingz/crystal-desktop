// Colour conversions shared by the HDR shaders. Composition works in
// "extended gamma 2.2": power-2.2-encoded values where 1.0 is SDR white,
// values above it are brighter (HDR only), and negative values are colours
// outside BT.709. Using pure power 2.2 (matching physical SDR displays)
// avoids the piecewise sRGB linear toe lifting SDR shadows and dark UI in
// HDR mode, while SDR content blends exactly as on an SDR display.

// Row-major constants: `v * M` applies the matrix as written.
const mat3 BT709_TO_BT2020 = mat3(
    0.627404, 0.329283, 0.043313,
    0.069097, 0.919540, 0.011362,
    0.016391, 0.088013, 0.895595);
const mat3 BT2020_TO_BT709 = mat3(
    1.660491, -0.587641, -0.072850,
    -0.124550, 1.132900, -0.008349,
    -0.018151, -0.100579, 1.118730);
const mat3 P3_TO_BT709 = mat3(
    1.224940, -0.224940, 0.000000,
    -0.042057, 1.042057, 0.000000,
    -0.019638, -0.078636, 1.098274);
const mat3 P3_TO_BT2020 = mat3(
    0.753833, 0.198597, 0.047570,
    0.045744, 0.941777, 0.012479,
    -0.001210, 0.017602, 0.983609);
const mat3 DCI_P3_TO_BT709 = mat3(
    1.157516, -0.154962, -0.002554,
    -0.041500, 1.045568, -0.004068,
    -0.018050, -0.078578, 1.096628);
const mat3 DCI_P3_TO_BT2020 = mat3(
    0.711783, 0.243661, 0.044556,
    0.041615, 0.949842, 0.008543,
    -0.000845, 0.019110, 0.981735);
const mat3 ADOBE_RGB_TO_BT709 = mat3(
    1.398356, -0.398356, 0.000000,
    0.000000, 1.000000, 0.000000,
    0.000000, -0.042929, 1.042929);
const mat3 ADOBE_RGB_TO_BT2020 = mat3(
    0.877334, 0.077494, 0.045172,
    0.096623, 0.891527, 0.011850,
    0.022921, 0.043037, 0.934042);
// BT.2020 linear <-> Bradford cone-response (LMS) space for HDR-aware Night Light.
const mat3 BT2020_TO_LMS = mat3(
    0.640124, 0.305534, -0.004280,
    -0.027709, 1.054288, 0.013857,
    0.006783, -0.011914, 1.094898);
const mat3 LMS_TO_BT2020 = mat3(
    1.542725, -0.446952, 0.011687,
    0.040666, 0.936590, -0.011695,
    -0.009114, 0.012960, 0.913128);

vec3 srgb_decode(vec3 c) {
    vec3 a = abs(c);
    vec3 linear = mix(a / 12.92, pow((max(a, 0.04045) + 0.055) / 1.055, vec3(2.4)), greaterThan(a, vec3(0.04045)));
    return sign(c) * linear;
}

vec3 srgb_encode(vec3 c) {
    vec3 a = abs(c);
    vec3 encoded = mix(a * 12.92, 1.055 * pow(max(a, 0.0031308), vec3(1.0 / 2.4)) - 0.055, greaterThan(a, vec3(0.0031308)));
    return sign(c) * encoded;
}

vec3 gamma22_decode(vec3 c) {
    vec3 a = abs(c);
    vec3 linear = mix(vec3(0.0), pow(max(a, 1e-7), vec3(2.2)), greaterThan(a, vec3(1e-7)));
    return sign(c) * linear;
}

vec3 gamma22_encode(vec3 c) {
    vec3 a = abs(c);
    vec3 encoded = mix(vec3(0.0), pow(max(a, 1e-7), vec3(1.0 / 2.2)), greaterThan(a, vec3(1e-7)));
    return sign(c) * encoded;
}

const float PQ_M1 = 2610.0 / 16384.0;
const float PQ_M2 = 2523.0 / 4096.0 * 128.0;
const float PQ_C1 = 3424.0 / 4096.0;
const float PQ_C2 = 2413.0 / 4096.0 * 32.0;
const float PQ_C3 = 2392.0 / 4096.0 * 32.0;

// PQ signal to cd/m².
vec3 pq_decode(vec3 signal) {
    vec3 s = clamp(signal, 0.0, 1.0);
    vec3 p = mix(vec3(0.0), pow(max(s, 1e-7), vec3(1.0 / PQ_M2)), greaterThan(s, vec3(0.0)));
    vec3 num = max(p - PQ_C1, 0.0);
    vec3 den = max(PQ_C2 - PQ_C3 * p, 1e-7);
    vec3 y = mix(vec3(0.0), pow(max(num / den, 1e-7), vec3(1.0 / PQ_M1)), greaterThan(num, vec3(0.0)));
    return y * 10000.0;
}

// cd/m² to a PQ signal.
vec3 pq_encode(vec3 nits) {
    vec3 n = clamp(nits / 10000.0, 0.0, 1.0);
    vec3 y = mix(vec3(0.0), pow(max(n, 1e-7), vec3(PQ_M1)), greaterThan(n, vec3(0.0)));
    return pow(max((PQ_C1 + PQ_C2 * y) / (1.0 + PQ_C3 * y), 1e-7), vec3(PQ_M2));
}

const float HLG_A = 0.17883277;
const float HLG_B = 1.0 - 4.0 * HLG_A;
const float HLG_C = 0.55991073;

// BT.2100 HLG signal to cd/m² on a 1000 cd/m² reference display.
vec3 hlg_decode(vec3 signal) {
    vec3 s = clamp(signal, 0.0, 1.0);
    vec3 lo = (s * s) / 3.0;
    vec3 hi = (exp((s - HLG_C) / HLG_A) + HLG_B) / 12.0;
    vec3 scene = mix(lo, hi, greaterThan(s, vec3(0.5)));
    float ys = dot(scene, vec3(0.2627, 0.6780, 0.0593));
    float ootf = ys > 0.0 ? pow(max(ys, 1e-7), 0.2) : 0.0;
    return scene * ootf * 1000.0;
}

// Compresses linear light (1.0 = SDR white) whose brightest channel may
// reach `peak` into `headroom`, leaving everything below 75% of it alone.
vec3 tone_map(vec3 c, float peak, float headroom) {
    float m = max(max(c.r, c.g), c.b);
    float knee = 0.75 * headroom;
    if (m <= knee || peak <= headroom) {
        return m > headroom ? c * (headroom / m) : c;
    }
    float t = (m - knee) / (headroom - knee);
    float w = max((peak - knee) / (headroom - knee), 1.0001);
    float mapped = knee + (headroom - knee) * t * (1.0 + t / (w * w)) / (1.0 + t);
    return c * (min(mapped, headroom) / m);
}
