//! Our own upscale in place of the title's FidelityFX one (`VICTORY_UPSCALE`,
//! the loader): FSR 4's machine-learned passes need pipelines the host cannot
//! make, and what they left made trails behind everything that moved. Each of
//! the title's upscale dispatches is, instead:
//! - a resampling of the colour it rendered into the output it asked for: a
//!   Catmull-Rom filter (nine bilinear taps), offset by the frame's jitter,
//!   ringing bounded by the nearest texels, a light sharpening
//!   (`VICTORY_UPSCALE_SHARPEN`, 0.35);
//! - then a light temporal pass (`VICTORY_UPSCALE_TAA`, on; `0`: off): the
//!   frames before, kept at output size, followed by the title's motion
//!   vectors and bounded by the colours around each point this frame
//!   (variance clipping), so that what moved leaves no trail. A tenth of the
//!   current frame (`VICTORY_UPSCALE_BLEND`, 0.08), more where things move fast.
//!   It smooths the dithering and the stair-steps the title leaves to its
//!   upscaler.

use std::sync::{Mutex, OnceLock};

use windows::Win32::Graphics::Direct3D::Fxc::D3DCompile;
use windows::Win32::Graphics::Direct3D::ID3DBlob;
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::core::s;

use crate::host::HostList;

const SOURCE: &str = r#"
#define RS "DescriptorTable(SRV(t0, numDescriptors=2), UAV(u0, numDescriptors=3)), RootConstants(num32BitConstants=16, b0), StaticSampler(s0, filter=FILTER_MIN_MAG_MIP_LINEAR, addressU=TEXTURE_ADDRESS_CLAMP, addressV=TEXTURE_ADDRESS_CLAMP)"
Texture2D<float4> src : register(t0);
Texture2D<float4> motion : register(t1);
RWTexture2D<float4> dst : register(u0);
RWTexture2D<float4> before : register(u1);
RWTexture2D<float4> after : register(u2);
SamplerState lin : register(s0);
cbuffer C : register(b0) {
    float2 used;     // the rendered part of src, in texels
    float2 out_;     // dst's size
    float2 jitter;   // texels, as the title gave it
    float2 mv_scale; // to render texels
    float sharp;
    uint srgb;       // dst is stored as UNORM over sRGB memory: encode
    uint temporal;   // 0: spatial only; 1: with the frames before; 2: first frame
    float blend;     // the current frame's share
    float mv_sign;
    uint has_motion;
    float gamma;     // variance clipping width
    float pad;
};
static const float3 LUMA = float3(0.2126, 0.7152, 0.0722);
float2 texel_size() { uint w, h; src.GetDimensions(w, h); return float2(w, h); }
float4 tap(float2 at, float2 size) { return src.SampleLevel(lin, at / size, 0); }
float3 catmull(float2 pos, float2 size) {
    float2 c = floor(pos - 0.5) + 0.5;
    float2 f = pos - c;
    float2 w0 = f * (-0.5 + f * (1.0 - 0.5 * f));
    float2 w1 = 1.0 + f * f * (-2.5 + 1.5 * f);
    float2 w2 = f * (0.5 + f * (2.0 - 1.5 * f));
    float2 w3 = f * f * (-0.5 + 0.5 * f);
    float2 w12 = w1 + w2;
    float2 m = c + w2 / w12;
    float2 a = c - 1.0, b = c + 2.0;
    float3 r = 0;
    r += tap(float2(a.x, a.y), size).rgb * (w0.x * w0.y);
    r += tap(float2(m.x, a.y), size).rgb * (w12.x * w0.y);
    r += tap(float2(b.x, a.y), size).rgb * (w3.x * w0.y);
    r += tap(float2(a.x, m.y), size).rgb * (w0.x * w12.y);
    r += tap(float2(m.x, m.y), size).rgb * (w12.x * w12.y);
    r += tap(float2(b.x, m.y), size).rgb * (w3.x * w12.y);
    r += tap(float2(a.x, b.y), size).rgb * (w0.x * w3.y);
    r += tap(float2(m.x, b.y), size).rgb * (w12.x * w3.y);
    r += tap(float2(b.x, b.y), size).rgb * (w3.x * w3.y);
    return r;
}
float3 encode(float3 c) {
    c = saturate(c);
    return c <= 0.0031308 ? c * 12.92 : 1.055 * pow(c, 1.0 / 2.4) - 0.055;
}
// The frames before at `p` (output texels), bilinear over loads.
float3 history(float2 p) {
    float2 q = clamp(p - 0.5, 0.0, out_ - 1.0);
    int2 i = int2(floor(q));
    float2 f = q - float2(i);
    int2 hi = min(i + 1, int2(out_) - 1);
    float3 a = before[i].rgb, b = before[int2(hi.x, i.y)].rgb;
    float3 c = before[int2(i.x, hi.y)].rgb, d = before[hi].rgb;
    return lerp(lerp(a, b, f.x), lerp(c, d, f.x), f.y);
}
[RootSignature(RS)]
[numthreads(8, 8, 1)]
void main(uint3 id : SV_DispatchThreadID) {
    if (id.x >= (uint)out_.x || id.y >= (uint)out_.y) return;
    float2 size = texel_size();
    float2 uv = (id.xy + 0.5) / out_;
    float2 pos = clamp(uv * used + jitter, 0.5, used - 0.5);
    float3 c = catmull(pos, size);
    float2 n = floor(pos - 0.5) + 0.5;
    float3 t00 = tap(n, size).rgb, t10 = tap(n + float2(1, 0), size).rgb;
    float3 t01 = tap(n + float2(0, 1), size).rgb, t11 = tap(n + 1, size).rgb;
    float3 lo = min(min(t00, t10), min(t01, t11)), hi = max(max(t00, t10), max(t01, t11));
    float3 soft = tap(pos, size).rgb;
    c = clamp(c + (c - soft) * sharp, lo, hi);
    c = max(c, 0);
    float3 result = c;
    if (temporal == 1) {
        // The colours around this point now: their mean and spread.
        float2 centre = floor(pos) + 0.5;
        float3 m1 = 0, m2 = 0;
        float3 bmin = 1e30, bmax = -1e30;
        float2 mv = 0;
        float longest = -1;
        for (int y = -1; y <= 1; y++) {
            for (int x = -1; x <= 1; x++) {
                float2 at = clamp(centre + float2(x, y), 0.5, used - 0.5);
                float3 s_ = tap(at, size).rgb;
                m1 += s_; m2 += s_ * s_;
                bmin = min(bmin, s_); bmax = max(bmax, s_);
                if (has_motion != 0) {
                    // The longest vector around: edges of what moves keep its motion.
                    float2 v = motion.Load(int3(int2(at), 0)).xy;
                    float l = dot(v, v);
                    if (l > longest) { longest = l; mv = v; }
                }
            }
        }
        float3 mean = m1 / 9.0;
        float3 sigma = sqrt(max(m2 / 9.0 - mean * mean, 0.0));
        float3 clo = max(mean - gamma * sigma, bmin), chi = min(mean + gamma * sigma, bmax);
        float2 moved = mv * mv_scale * mv_sign;            // render texels
        float2 was = uv + moved / used;                     // where this point was
        float speed = length(moved * out_ / used);          // output texels a frame
        float a = blend;
        float3 h = c;
        if (all(was >= 0.0) && all(was <= 1.0)) {
            h = clamp(history(was * out_), clo, chi);
            a = lerp(blend, 0.35, saturate(speed / 32.0));
        } else {
            a = 1.0;
        }
        // Where there is little history to lean on (just uncovered, fast
        // motion), the title's noisy effects (reflections, occlusion) show
        // as speckles: pull a noisy point towards the mean around it, by how
        // noisy the neighbourhood is.
        float noise = saturate(dot(sigma, LUMA) / (dot(mean, LUMA) + 0.05));
        float alone = saturate((a - blend) / max(0.35 - blend, 1e-3));
        c = lerp(c, mean, 0.6 * noise * alone);
        // Weighted by brightness: one bright texel does not flicker the mean.
        float wc = a / (1.0 + dot(c, LUMA)), wh = (1.0 - a) / (1.0 + dot(h, LUMA));
        result = (c * wc + h * wh) / max(wc + wh, 1e-6);
    }
    if (temporal != 0) after[id.xy] = float4(result, 1);
    dst[id.xy] = float4(srgb != 0 ? encode(result) : result, 1);
}
"#;

struct Pipeline {
    root: ID3D12RootSignature,
    pso: ID3D12PipelineState,
}
// SAFETY: D3D12 objects are free-threaded.
unsafe impl Send for Pipeline {}
// SAFETY: as above.
unsafe impl Sync for Pipeline {}

/// The frames before, at output size: read one, write the other, by turns.
struct History {
    textures: [ID3D12Resource; 2],
    size: (u32, u32),
    turn: usize,
}
// SAFETY: D3D12 objects are free-threaded.
unsafe impl Send for History {}

static HISTORY: Mutex<Option<History>> = Mutex::new(None);

fn compile() -> windows::core::Result<ID3DBlob> {
    let mut code: Option<ID3DBlob> = None;
    let mut errors: Option<ID3DBlob> = None;
    // SAFETY: the source and names live through the call; the out pointers
    // are ours.
    let r = unsafe {
        D3DCompile(
            SOURCE.as_ptr().cast(),
            SOURCE.len(),
            s!("upscale"),
            None,
            None,
            s!("main"),
            s!("cs_5_1"),
            0,
            0,
            &mut code,
            Some(&mut errors),
        )
    };
    if let Err(e) = r {
        if let Some(errors) = errors {
            // SAFETY: the blob's own bytes.
            let text = unsafe {
                String::from_utf8_lossy(std::slice::from_raw_parts(
                    errors.GetBufferPointer().cast::<u8>(),
                    errors.GetBufferSize(),
                ))
                .into_owned()
            };
            tracing::warn!(%text, "VICTORY_UPSCALE: the shader did not compile");
        }
        return Err(e);
    }
    code.ok_or_else(|| windows::core::Error::from(windows::Win32::Foundation::E_FAIL))
}

fn pipeline(device: &ID3D12Device) -> Option<&'static Pipeline> {
    static P: OnceLock<Option<Pipeline>> = OnceLock::new();
    P.get_or_init(|| {
        let made = (|| -> windows::core::Result<Pipeline> {
            let cs = compile()?;
            // SAFETY: the blob's own bytes, alive through the calls.
            unsafe {
                let bytes = std::slice::from_raw_parts(cs.GetBufferPointer().cast::<u8>(), cs.GetBufferSize());
                let root: ID3D12RootSignature = device.CreateRootSignature(0, bytes)?;
                let desc = D3D12_COMPUTE_PIPELINE_STATE_DESC {
                    pRootSignature: std::mem::transmute_copy(&root),
                    CS: D3D12_SHADER_BYTECODE {
                        pShaderBytecode: cs.GetBufferPointer(),
                        BytecodeLength: cs.GetBufferSize(),
                    },
                    ..Default::default()
                };
                let pso = device.CreateComputePipelineState(&desc)?;
                Ok(Pipeline { root, pso })
            }
        })();
        match made {
            Ok(p) => Some(p),
            Err(error) => {
                tracing::warn!(%error, "VICTORY_UPSCALE: no pipeline; the output is left as it is");
                None
            }
        }
    })
    .as_ref()
}

fn number(name: &str, default: f32, range: (f32, f32)) -> f32 {
    std::env::var(name).ok().and_then(|v| v.trim().parse().ok()).unwrap_or(default).clamp(range.0, range.1)
}

fn sharpen() -> f32 {
    static S: OnceLock<f32> = OnceLock::new();
    *S.get_or_init(|| number("VICTORY_UPSCALE_SHARPEN", 0.35, (0.0, 2.0)))
}

/// How the jitter the title gives moves the sampling (`VICTORY_UPSCALE_JITTER`:
/// 1, the default, by it; -1 against it; 0 not at all).
fn jitter_sign() -> f32 {
    static S: OnceLock<f32> = OnceLock::new();
    *S.get_or_init(|| number("VICTORY_UPSCALE_JITTER", 1.0, (-1.0, 1.0)))
}

/// The temporal pass (`VICTORY_UPSCALE_TAA`, on unless `0`).
fn temporal() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var("VICTORY_UPSCALE_TAA").map_or(true, |v| v.trim() != "0"))
}

/// A format a shader can read `format`'s memory as.
fn readable(format: DXGI_FORMAT) -> DXGI_FORMAT {
    match format.0 {
        1 => DXGI_FORMAT_R32G32B32A32_FLOAT,
        9 => DXGI_FORMAT_R16G16B16A16_FLOAT,
        15 => DXGI_FORMAT_R16G16_FLOAT,
        23 => DXGI_FORMAT_R10G10B10A2_UNORM,
        27 => DXGI_FORMAT_R8G8B8A8_UNORM,
        33 => DXGI_FORMAT_R16G16_FLOAT,
        39 => DXGI_FORMAT_R32_FLOAT,
        90 => DXGI_FORMAT_B8G8R8A8_UNORM,
        _ => format,
    }
}

/// A format a shader can store into `format`'s memory as, and whether what
/// it stores must be encoded as sRGB first.
fn writable(format: DXGI_FORMAT) -> (DXGI_FORMAT, bool) {
    match readable(format).0 {
        29 => (DXGI_FORMAT_R8G8B8A8_UNORM, true),
        91 => (DXGI_FORMAT_B8G8R8A8_UNORM, true),
        f => (DXGI_FORMAT(f), false),
    }
}

/// Two textures of `size` for the frames before, in the state the pass
/// keeps them in (unordered access).
fn history_textures(device: &ID3D12Device, size: (u32, u32)) -> Option<[ID3D12Resource; 2]> {
    let desc = D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
        Width: u64::from(size.0),
        Height: size.1,
        DepthOrArraySize: 1,
        MipLevels: 1,
        Format: DXGI_FORMAT_R16G16B16A16_FLOAT,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Flags: D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
        ..Default::default()
    };
    let make = || -> Option<ID3D12Resource> {
        let mut texture: Option<ID3D12Resource> = None;
        // SAFETY: plain creation of a texture on the card.
        unsafe {
            device
                .CreateCommittedResource(
                    &D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() },
                    D3D12_HEAP_FLAG_NONE,
                    &desc,
                    D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                    None,
                    &mut texture,
                )
                .ok()?;
        }
        texture
    };
    Some([make()?, make()?])
}

/// Records the upscale of `src` (rendered over its first `size` texels,
/// width in the low half, height in the high half) into all of `dst`, on
/// `list`, with the motion vectors `motion` (render texels times `mv_scale`)
/// if given; all in the states a compute shader reads and writes them in.
/// `false` (nothing recorded) if `dst` takes no stores or there is no
/// pipeline.
pub(crate) fn record(
    list: &HostList,
    dst: &ID3D12Resource,
    src: &ID3D12Resource,
    motion: Option<&ID3D12Resource>,
    jitter: [f32; 2],
    mv_scale: [f32; 2],
    size: u32,
) -> bool {
    let Some(host) = crate::host::host() else {
        return false;
    };
    // SAFETY: live resources.
    let (to, from) = unsafe { (dst.GetDesc(), src.GetDesc()) };
    if !to.Flags.contains(D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS)
        || to.Dimension != D3D12_RESOURCE_DIMENSION_TEXTURE2D
        || from.Dimension != D3D12_RESOURCE_DIMENSION_TEXTURE2D
    {
        static ONCE: std::sync::Once = std::sync::Once::new();
        ONCE.call_once(|| tracing::warn!(flags = to.Flags.0, "VICTORY_UPSCALE: the output takes no stores; left as it is"));
        return false;
    }
    let Some(p) = pipeline(&host.device) else {
        return false;
    };
    let (out_w, out_h) = (to.Width as u32, to.Height);
    let mut used = [(size & 0xffff) as f32, (size >> 16) as f32];
    if used[0] < 1.0 || used[1] < 1.0 || used[0] > from.Width as f32 || used[1] > from.Height as f32 {
        used = [from.Width as f32, from.Height as f32];
    }
    let (uav_format, srgb) = writable(to.Format);
    // The motion vectors, if their texture is one a shader can read.
    let motion = motion.filter(|m| {
        // SAFETY: a live resource.
        let d = unsafe { m.GetDesc() };
        d.Dimension == D3D12_RESOURCE_DIMENSION_TEXTURE2D && !d.Flags.contains(D3D12_RESOURCE_FLAG_DENY_SHADER_RESOURCE)
    });
    // The frames before.
    let mut history = HISTORY.lock().unwrap_or_else(|e| e.into_inner());
    let mut first = false;
    let temporal = temporal()
        && {
            if history.as_ref().is_none_or(|h| h.size != (out_w, out_h)) {
                *history = history_textures(&host.device, (out_w, out_h)).map(|textures| History { textures, size: (out_w, out_h), turn: 0 });
                first = true;
            }
            history.is_some()
        };
    let mode = match (temporal, first) {
        (false, _) => 0u32,
        (true, false) => 1,
        (true, true) => 2,
    };
    let sign = jitter_sign();
    let constants: [u32; 16] = [
        used[0].to_bits(),
        used[1].to_bits(),
        (out_w as f32).to_bits(),
        (out_h as f32).to_bits(),
        (jitter[0] * sign).to_bits(),
        (jitter[1] * sign).to_bits(),
        mv_scale[0].to_bits(),
        mv_scale[1].to_bits(),
        sharpen().to_bits(),
        u32::from(srgb),
        mode,
        number("VICTORY_UPSCALE_BLEND", 0.08, (0.02, 1.0)).to_bits(),
        number("VICTORY_UPSCALE_MV_SIGN", 1.0, (-1.0, 1.0)).to_bits(),
        u32::from(motion.is_some()),
        number("VICTORY_UPSCALE_CLIP", 1.25, (0.25, 4.0)).to_bits(),
        0,
    ];
    // SAFETY: an open list, live resources, a heap kept by the list until it
    // has run.
    unsafe {
        let Ok(heap) = host.device.CreateDescriptorHeap::<ID3D12DescriptorHeap>(&D3D12_DESCRIPTOR_HEAP_DESC {
            Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
            NumDescriptors: 5,
            Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
            NodeMask: 0,
        }) else {
            return false;
        };
        list.keep(&heap);
        let step = host.device.GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV) as usize;
        let cpu = heap.GetCPUDescriptorHandleForHeapStart();
        let at = |i: usize| D3D12_CPU_DESCRIPTOR_HANDLE { ptr: cpu.ptr + i * step };
        let srv = |format: DXGI_FORMAT| D3D12_SHADER_RESOURCE_VIEW_DESC {
            Format: format,
            ViewDimension: D3D12_SRV_DIMENSION_TEXTURE2D,
            Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
            Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                Texture2D: D3D12_TEX2D_SRV { MipLevels: 1, ..Default::default() },
            },
        };
        let uav = |format: DXGI_FORMAT| D3D12_UNORDERED_ACCESS_VIEW_DESC {
            Format: format,
            ViewDimension: D3D12_UAV_DIMENSION_TEXTURE2D,
            Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 { Texture2D: D3D12_TEX2D_UAV::default() },
        };
        host.device.CreateShaderResourceView(src, Some(&srv(readable(from.Format))), at(0));
        match motion {
            // SAFETY: a live resource.
            Some(m) => host.device.CreateShaderResourceView(m, Some(&srv(readable(m.GetDesc().Format))), at(1)),
            None => host.device.CreateShaderResourceView(src, Some(&srv(readable(from.Format))), at(1)),
        }
        host.device.CreateUnorderedAccessView(dst, None, Some(&uav(uav_format)), at(2));
        let (read, write) = match history.as_mut() {
            Some(h) if temporal => {
                let t = h.turn;
                h.turn ^= 1;
                list.keep(&h.textures[0]);
                list.keep(&h.textures[1]);
                (h.textures[t].clone(), h.textures[t ^ 1].clone())
            }
            // Unused: the destination again, in both slots.
            _ => (dst.clone(), dst.clone()),
        };
        let format = if temporal { DXGI_FORMAT_R16G16B16A16_FLOAT } else { uav_format };
        host.device.CreateUnorderedAccessView(&read, None, Some(&uav(format)), at(3));
        host.device.CreateUnorderedAccessView(&write, None, Some(&uav(format)), at(4));
        let l = &list.list;
        // What the last frame wrote to the frames before is there.
        l.ResourceBarrier(&[D3D12_RESOURCE_BARRIER { Type: D3D12_RESOURCE_BARRIER_TYPE_UAV, ..Default::default() }]);
        l.SetDescriptorHeaps(&[Some(heap.clone())]);
        l.SetComputeRootSignature(&p.root);
        l.SetPipelineState(&p.pso);
        l.SetComputeRootDescriptorTable(0, heap.GetGPUDescriptorHandleForHeapStart());
        l.SetComputeRoot32BitConstants(1, 16, constants.as_ptr().cast(), 0);
        l.Dispatch(out_w.div_ceil(8), out_h.div_ceil(8), 1);
    }
    drop(history);
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        tracing::info!(
            from = format_args!("{}x{} ({:?})", from.Width, from.Height, from.Format),
            used = format_args!("{}x{}", used[0], used[1]),
            to = format_args!("{out_w}x{out_h} ({:?}, stored as {uav_format:?}, sRGB {srgb})", to.Format),
            motion = motion.is_some(),
            temporal,
            sharpen = sharpen(),
            "VICTORY_UPSCALE: the first upscale recorded"
        );
    });
    true
}
