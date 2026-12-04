//! Our own upscale in place of the title's FidelityFX one (`VICTORY_UPSCALE`,
//! the loader): FSR 4's machine-learned passes need pipelines the host cannot
//! make, and what they left made trails behind everything that moved. Each of
//! the title's upscale dispatches is, instead, a resampling of the colour it
//! rendered into the output it asked for: a Catmull-Rom filter (nine bilinear
//! taps), offset by the frame's jitter so that the picture holds still, and a
//! light sharpening (`VICTORY_UPSCALE_SHARPEN`, 0.25; 0 for none).

use std::sync::OnceLock;

use windows::Win32::Graphics::Direct3D::Fxc::D3DCompile;
use windows::Win32::Graphics::Direct3D::ID3DBlob;
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::core::s;

use crate::host::HostList;

const SOURCE: &str = r#"
#define RS "DescriptorTable(SRV(t0), UAV(u0)), RootConstants(num32BitConstants=8, b0), StaticSampler(s0, filter=FILTER_MIN_MAG_MIP_LINEAR, addressU=TEXTURE_ADDRESS_CLAMP, addressV=TEXTURE_ADDRESS_CLAMP)"
Texture2D<float4> src : register(t0);
RWTexture2D<float4> dst : register(u0);
SamplerState lin : register(s0);
cbuffer C : register(b0) {
    float2 used;    // the rendered part of src, in texels
    float2 out_;    // dst's size
    float2 jitter;  // texels, as the title gave it
    float sharp;
    uint srgb;      // dst is stored as UNORM over sRGB memory: encode
};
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
[RootSignature(RS)]
[numthreads(8, 8, 1)]
void main(uint3 id : SV_DispatchThreadID) {
    if (id.x >= (uint)out_.x || id.y >= (uint)out_.y) return;
    float2 size = texel_size();
    float2 pos = (id.xy + 0.5) * used / out_ + jitter;
    pos = clamp(pos, 0.5, used - 0.5);
    float3 c = catmull(pos, size);
    // The nearest texels bound the result: no rings around edges.
    float2 n = floor(pos - 0.5) + 0.5;
    float3 t00 = tap(n, size).rgb, t10 = tap(n + float2(1, 0), size).rgb;
    float3 t01 = tap(n + float2(0, 1), size).rgb, t11 = tap(n + 1, size).rgb;
    float3 lo = min(min(t00, t10), min(t01, t11)), hi = max(max(t00, t10), max(t01, t11));
    float3 soft = tap(pos, size).rgb;
    c = clamp(c + (c - soft) * sharp, lo, hi);
    c = max(c, 0);
    dst[id.xy] = float4(srgb != 0 ? encode(c) : c, 1);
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

fn sharpen() -> f32 {
    static S: OnceLock<f32> = OnceLock::new();
    *S.get_or_init(|| {
        std::env::var("VICTORY_UPSCALE_SHARPEN").ok().and_then(|v| v.trim().parse().ok()).unwrap_or(0.25f32).clamp(0.0, 2.0)
    })
}

/// How the jitter the title gives moves the sampling (`VICTORY_UPSCALE_JITTER`:
/// 1, the default, by it; -1 against it; 0 not at all).
fn jitter_sign() -> f32 {
    static S: OnceLock<f32> = OnceLock::new();
    *S.get_or_init(|| std::env::var("VICTORY_UPSCALE_JITTER").ok().and_then(|v| v.trim().parse().ok()).unwrap_or(1.0f32))
}

/// A format a shader can read `format`'s memory as.
fn readable(format: DXGI_FORMAT) -> DXGI_FORMAT {
    match format.0 {
        1 => DXGI_FORMAT_R32G32B32A32_FLOAT,
        9 => DXGI_FORMAT_R16G16B16A16_FLOAT,
        23 => DXGI_FORMAT_R10G10B10A2_UNORM,
        27 => DXGI_FORMAT_R8G8B8A8_UNORM,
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

/// Records the resampling of `src` (rendered over its first `size` texels,
/// width in the low half, height in the high half) into all of `dst`, on
/// `list`; both in the states a compute shader reads and writes them in.
/// `false` (nothing recorded) if `dst` takes no stores or there is no
/// pipeline.
pub(crate) fn record(
    list: &HostList,
    dst: &ID3D12Resource,
    src: &ID3D12Resource,
    jitter: [f32; 2],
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
    let sign = jitter_sign();
    let constants: [u32; 8] = [
        used[0].to_bits(),
        used[1].to_bits(),
        (out_w as f32).to_bits(),
        (out_h as f32).to_bits(),
        (jitter[0] * sign).to_bits(),
        (jitter[1] * sign).to_bits(),
        sharpen().to_bits(),
        u32::from(srgb),
    ];
    // SAFETY: an open list, live resources, a heap kept by the list until it
    // has run.
    unsafe {
        let Ok(heap) = host.device.CreateDescriptorHeap::<ID3D12DescriptorHeap>(&D3D12_DESCRIPTOR_HEAP_DESC {
            Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
            NumDescriptors: 2,
            Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
            NodeMask: 0,
        }) else {
            return false;
        };
        list.keep(&heap);
        let step = host.device.GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV) as usize;
        let cpu = heap.GetCPUDescriptorHandleForHeapStart();
        let srv = D3D12_SHADER_RESOURCE_VIEW_DESC {
            Format: readable(from.Format),
            ViewDimension: D3D12_SRV_DIMENSION_TEXTURE2D,
            Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
            Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                Texture2D: D3D12_TEX2D_SRV { MipLevels: 1, ..Default::default() },
            },
        };
        host.device.CreateShaderResourceView(src, Some(&srv), cpu);
        let uav = D3D12_UNORDERED_ACCESS_VIEW_DESC {
            Format: uav_format,
            ViewDimension: D3D12_UAV_DIMENSION_TEXTURE2D,
            Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 { Texture2D: D3D12_TEX2D_UAV::default() },
        };
        host.device.CreateUnorderedAccessView(dst, None, Some(&uav), D3D12_CPU_DESCRIPTOR_HANDLE { ptr: cpu.ptr + step });
        let l = &list.list;
        l.SetDescriptorHeaps(&[Some(heap.clone())]);
        l.SetComputeRootSignature(&p.root);
        l.SetPipelineState(&p.pso);
        l.SetComputeRootDescriptorTable(0, heap.GetGPUDescriptorHandleForHeapStart());
        l.SetComputeRoot32BitConstants(1, 8, constants.as_ptr().cast(), 0);
        l.Dispatch(out_w.div_ceil(8), out_h.div_ceil(8), 1);
    }
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        tracing::info!(
            from = format_args!("{}x{} ({:?})", from.Width, from.Height, from.Format),
            used = format_args!("{}x{}", used[0], used[1]),
            to = format_args!("{out_w}x{out_h} ({:?}, stored as {uav_format:?}, sRGB {srgb})", to.Format),
            sharpen = sharpen(),
            "VICTORY_UPSCALE: the first resampling recorded"
        );
    });
    true
}
