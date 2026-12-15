#include <metal_stdlib>
using namespace metal;

struct VOut { float4 pos [[position]]; float2 uv; };

// Single oversized triangle covering the screen — no vertex buffer.
vertex VOut fullscreen_vertex(uint vid [[vertex_id]]) {
    float2 p = float2((vid << 1) & 2, vid & 2);
    VOut o;
    o.pos = float4(p * 2.0 - 1.0, 0.0, 1.0);
    o.uv = float2(p.x, 1.0 - p.y);
    return o;
}

// NV12, BT.709 video range → sRGB. (HDR / Main10 path comes later with EDR.)
fragment float4 nv12_bt709_fragment(VOut in [[stage_in]],
                                    texture2d<float> yTex [[texture(0)]],
                                    texture2d<float> uvTex [[texture(1)]]) {
    constexpr sampler s(filter::linear, address::clamp_to_edge);
    float y = (yTex.sample(s, in.uv).r - 16.0 / 255.0) * (255.0 / 219.0);
    float2 c = (uvTex.sample(s, in.uv).rg - 128.0 / 255.0) * (255.0 / 224.0);
    float3 rgb = float3(y + 1.5748 * c.y,
                        y - 0.1873 * c.x - 0.4681 * c.y,
                        y + 1.8556 * c.x);
    return float4(saturate(rgb), 1.0);
}
