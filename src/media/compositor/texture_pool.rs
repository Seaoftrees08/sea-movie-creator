//! GPU テクスチャプール（素材フレームキャッシュおよびピンポン／ダウンスケール描画ターゲット管理）。

use std::collections::{HashMap, VecDeque};

use crate::core::ids::AssetId;
use crate::media::decoder::VideoFrameBuffer;

const GPU_TEXTURE_BUDGET_BYTES: usize = 128 * 1024 * 1024;

/// GPU テクスチャキャッシュの識別キー。
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct GpuTextureKey {
    /// 論理素材 ID（プレースホルダ用 ID を含む）。
    pub asset_id: AssetId,
    /// フレーム番号（静止画・固定画像は `0`、字幕等はコンテンツハッシュ等を割り当てる）。
    pub frame_index: u64,
    /// ピクセル幅。
    pub width: u32,
    /// ピクセル高さ。
    pub height: u32,
}

struct CachedGpuTexture {
    texture: wgpu::Texture,
    view: wgpu::TextureView,
    byte_size: usize,
}

/// レンダーターゲット（フル解像度ピンポンペア + プレビュー出力サイズ）保持構造体。
pub(crate) struct CompositorTargets {
    pub project_width: u32,
    pub project_height: u32,
    pub ping: (wgpu::Texture, wgpu::TextureView),
    pub pong: (wgpu::Texture, wgpu::TextureView),
    pub output_width: u32,
    pub output_height: u32,
    pub output: (wgpu::Texture, wgpu::TextureView),
}

impl CompositorTargets {
    pub(crate) fn new(
        device: &wgpu::Device,
        project_width: u32,
        project_height: u32,
        output_width: u32,
        output_height: u32,
    ) -> Self {
        let pw = project_width.max(1);
        let ph = project_height.max(1);
        let ow = output_width.max(1);
        let oh = output_height.max(1);
        Self {
            project_width: pw,
            project_height: ph,
            ping: create_render_target(device, pw, ph, "sea_comp_ping"),
            pong: create_render_target(device, pw, ph, "sea_comp_pong"),
            output_width: ow,
            output_height: oh,
            output: create_render_target(device, ow, oh, "sea_comp_out"),
        }
    }

    pub(crate) fn ensure_sizes(
        &mut self,
        device: &wgpu::Device,
        project_width: u32,
        project_height: u32,
        output_width: u32,
        output_height: u32,
    ) {
        let pw = project_width.max(1);
        let ph = project_height.max(1);
        if self.project_width != pw || self.project_height != ph {
            self.project_width = pw;
            self.project_height = ph;
            self.ping = create_render_target(device, pw, ph, "sea_comp_ping");
            self.pong = create_render_target(device, pw, ph, "sea_comp_pong");
        }
        let ow = output_width.max(1);
        let oh = output_height.max(1);
        if self.output_width != ow || self.output_height != oh {
            self.output_width = ow;
            self.output_height = oh;
            self.output = create_render_target(device, ow, oh, "sea_comp_out");
        }
    }
}

/// GPU 側アップロード済み素材フレームの LRU テクスチャプール。
pub struct GpuTexturePool {
    budget_bytes: usize,
    used_bytes: usize,
    entries: HashMap<GpuTextureKey, CachedGpuTexture>,
    order: VecDeque<GpuTextureKey>,
}

impl GpuTexturePool {
    /// 既定容量（128 MiB）の GPU テクスチャプールを作成する。
    #[must_use]
    pub fn new() -> Self {
        Self {
            budget_bytes: GPU_TEXTURE_BUDGET_BYTES,
            used_bytes: 0,
            entries: HashMap::new(),
            order: VecDeque::new(),
        }
    }

    /// キャッシュ中のテクスチャ総バイト数を返す。
    #[must_use]
    pub const fn used_bytes(&self) -> usize {
        self.used_bytes
    }

    /// 登録済みテクスチャ数を返す。
    #[must_use]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// キャッシュが空かどうかを返す。
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// 全テクスチャキャッシュを破棄する。
    pub fn clear(&mut self) {
        self.entries.clear();
        self.order.clear();
        self.used_bytes = 0;
    }

    /// キーに一致するテクスチャを取得し、未登録であれば CPU バッファを GPU へ転送して登録する。
    pub(crate) fn get_or_upload_bgra(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        key: &GpuTextureKey,
        buffer: &VideoFrameBuffer,
    ) -> &wgpu::TextureView {
        if self.entries.contains_key(key) {
            self.touch_key(key);
            return &self.entries[key].view;
        }

        let max_dim = device.limits().max_texture_dimension_2d.max(1);
        let clamped = clamp_buffer_for_gpu_texture(buffer, max_dim);
        if let Some(resized) = &clamped {
            crate::core::logging::log_info(
                "media::texture_pool",
                &format!(
                    "clamped oversized texture {}x{} -> {}x{} (gpu max_dim={max_dim})",
                    buffer.width, buffer.height, resized.width, resized.height
                ),
            );
        }
        // レイアウト計算は元アセット論理解像度で行うため、アップロード解像度を制限しても構図は維持される
        let active_buf = clamped.as_ref().unwrap_or(buffer);

        let w = active_buf.width.max(1);
        let h = active_buf.height.max(1);
        let bgra_owned;
        let pixels = if active_buf.format == crate::media::decoder::FramePixelFormat::Bgra8 {
            &active_buf.data
        } else {
            bgra_owned = active_buf.to_bgra8();
            &bgra_owned
        };

        let texture = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("sea_layer_tex"),
            size: wgpu::Extent3d {
                width: w,
                height: h,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Bgra8Unorm,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        });

        queue.write_texture(
            wgpu::TexelCopyTextureInfo {
                texture: &texture,
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            pixels,
            wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(w.saturating_mul(4)),
                rows_per_image: Some(h),
            },
            wgpu::Extent3d {
                width: w,
                height: h,
                depth_or_array_layers: 1,
            },
        );

        let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
        let byte_size = usize::try_from(w)
            .unwrap_or(1)
            .saturating_mul(usize::try_from(h).unwrap_or(1))
            .saturating_mul(4);

        self.used_bytes = self.used_bytes.saturating_add(byte_size);
        self.order.push_back(key.clone());
        self.entries.insert(
            key.clone(),
            CachedGpuTexture {
                texture,
                view,
                byte_size,
            },
        );
        self.evict_over_budget(key);
        &self.entries[key].view
    }

    /// 1x1 透過クリア等の内部参照テクスチャを生成する。
    pub(crate) fn create_solid_texture_view(
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        width: u32,
        height: u32,
        bgra: [u8; 4],
    ) -> (wgpu::Texture, wgpu::TextureView) {
        let w = width.max(1);
        let h = height.max(1);
        let pixel_count = usize::try_from(w)
            .unwrap_or(1)
            .saturating_mul(usize::try_from(h).unwrap_or(1));
        let mut bytes = Vec::with_capacity(pixel_count.saturating_mul(4));
        for _ in 0..pixel_count {
            bytes.extend_from_slice(&bgra);
        }
        let texture = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("sea_solid_tex"),
            size: wgpu::Extent3d {
                width: w,
                height: h,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Bgra8Unorm,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        });
        queue.write_texture(
            wgpu::TexelCopyTextureInfo {
                texture: &texture,
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            &bytes,
            wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(w.saturating_mul(4)),
                rows_per_image: Some(h),
            },
            wgpu::Extent3d {
                width: w,
                height: h,
                depth_or_array_layers: 1,
            },
        );
        let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
        (texture, view)
    }

    fn touch_key(&mut self, key: &GpuTextureKey) {
        if let Some(pos) = self.order.iter().position(|k| k == key) {
            self.order.remove(pos);
        }
        self.order.push_back(key.clone());
    }

    fn evict_over_budget(&mut self, keep_key: &GpuTextureKey) {
        while self.used_bytes > self.budget_bytes && self.entries.len() > 1 {
            let Some(oldest) = self.order.pop_front() else {
                break;
            };
            if &oldest == keep_key {
                self.order.push_back(oldest);
                continue;
            }
            if let Some(removed) = self.entries.remove(&oldest) {
                drop(removed.texture);
                self.used_bytes = self.used_bytes.saturating_sub(removed.byte_size);
            }
        }
    }
}

impl Default for GpuTexturePool {
    fn default() -> Self {
        Self::new()
    }
}

fn create_render_target(
    device: &wgpu::Device,
    width: u32,
    height: u32,
    label: &str,
) -> (wgpu::Texture, wgpu::TextureView) {
    let texture = device.create_texture(&wgpu::TextureDescriptor {
        label: Some(label),
        size: wgpu::Extent3d {
            width,
            height,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: wgpu::TextureFormat::Bgra8Unorm,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT
            | wgpu::TextureUsages::TEXTURE_BINDING
            | wgpu::TextureUsages::COPY_SRC
            | wgpu::TextureUsages::COPY_DST,
        view_formats: &[],
    });
    let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
    (texture, view)
}

/// GPU テクスチャ寸法上限 `max_dim` を超えるバッファのみ縦横比を保って縮小したコピーを返す。
#[allow(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::cast_precision_loss
)]
fn clamp_buffer_for_gpu_texture(
    buffer: &VideoFrameBuffer,
    max_dim: u32,
) -> Option<VideoFrameBuffer> {
    let limit = max_dim.max(1);
    let longest = buffer.width.max(buffer.height);
    if longest <= limit {
        return None;
    }
    if let Ok(resized) =
        crate::media::image_loader::downscale_bgra8_if_needed(buffer.clone(), Some(limit))
    {
        return Some(resized);
    }
    // 高品質リサイズが失敗しても GPU 検証 panic を確実に防ぐため最近傍縮小へフォールバックする
    let ratio = f64::from(limit) / f64::from(longest);
    let target_w = ((f64::from(buffer.width) * ratio).round() as u32)
        .max(1)
        .min(limit);
    let target_h = ((f64::from(buffer.height) * ratio).round() as u32)
        .max(1)
        .min(limit);
    let src_bgra = buffer.to_bgra8();
    let src_w = buffer.width.max(1) as usize;
    let src_h = buffer.height.max(1) as usize;
    let dst_w = target_w as usize;
    let dst_h = target_h as usize;
    let mut dst = vec![0_u8; dst_w.saturating_mul(dst_h).saturating_mul(4)];
    for y in 0..dst_h {
        let sy = (y.saturating_mul(src_h) / dst_h).min(src_h.saturating_sub(1));
        for x in 0..dst_w {
            let sx = (x.saturating_mul(src_w) / dst_w).min(src_w.saturating_sub(1));
            let src_idx = (sy.saturating_mul(src_w).saturating_add(sx)).saturating_mul(4);
            let dst_idx = (y.saturating_mul(dst_w).saturating_add(x)).saturating_mul(4);
            if let (Some(src_px), Some(dst_px)) = (
                src_bgra.get(src_idx..src_idx + 4),
                dst.get_mut(dst_idx..dst_idx + 4),
            ) {
                dst_px.copy_from_slice(src_px);
            }
        }
    }
    VideoFrameBuffer::new_bgra8(target_w, target_h, dst).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clamp_buffer_for_gpu_texture_scales_oversized_and_skips_within_limit() -> Result<(), String>
    {
        let ok_buf = VideoFrameBuffer::solid_bgra8(
            1920,
            1080,
            crate::core::color::RgbaColor::new(255, 0, 0, 255),
        );
        assert!(clamp_buffer_for_gpu_texture(&ok_buf, 2048).is_none());

        let big_buf = VideoFrameBuffer::solid_bgra8(
            4000,
            2000,
            crate::core::color::RgbaColor::new(0, 0, 255, 255),
        );
        let resized = clamp_buffer_for_gpu_texture(&big_buf, 2048)
            .ok_or("expected oversized buffer to be clamped")?;
        assert_eq!(resized.width, 2048);
        assert_eq!(resized.height, 1024);
        Ok(())
    }
}
