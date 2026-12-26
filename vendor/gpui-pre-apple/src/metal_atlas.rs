use anyhow::{Context as _, Result};
use collections::FxHashMap;
use derive_more::{Deref, DerefMut};
use etagere::{AllocId, AtlasAllocator};
use gpui::{
    AtlasBackend, AtlasKey, AtlasState, AtlasTextureId, AtlasTextureKind, AtlasTextureList,
    AtlasTile, Bounds, DevicePixels, PlatformAtlas, Point, Size, TileId,
};
use metal::Device;
use parking_lot::{MappedMutexGuard, Mutex, MutexGuard};
use std::{
    borrow::Cow,
    collections::{BTreeSet, VecDeque},
    sync::Arc,
};

pub struct MetalAtlas(Mutex<AtlasState<MetalAtlasTextures>>);

impl MetalAtlas {
    pub(crate) fn new(device: Device, supports_shared_storage: bool) -> Self {
        MetalAtlas(Mutex::new(AtlasState::new(MetalAtlasTextures {
            device: AssertSend(device),
            supports_shared_storage,
            monochrome_textures: Default::default(),
            polychrome_textures: Default::default(),
            last_tile: 0,
            live_tiles: FxHashMap::default(),
            last_frame: 0,
            in_flight_frames: BTreeSet::new(),
            retired_tiles: VecDeque::new(),
        })))
    }

    pub(crate) fn begin_frame(self: &Arc<Self>) -> MetalAtlasFrame {
        let mut state = self.0.lock();
        let textures = &mut state.backend;
        textures.last_frame += 1;
        let id = textures.last_frame;
        textures.in_flight_frames.insert(id);
        MetalAtlasFrame {
            atlas: self.clone(),
            id,
        }
    }

    pub(crate) fn live_tiles(&self) -> MappedMutexGuard<'_, FxHashMap<u32, TileAllocation>> {
        MutexGuard::map(self.0.lock(), |state| &mut state.backend.live_tiles)
    }

    #[cfg(test)]
    pub(crate) fn texture_allocation(&self) -> (usize, u64) {
        let state = self.0.lock();
        let textures = &state.backend;
        let pages = [&textures.monochrome_textures, &textures.polychrome_textures]
            .into_iter()
            .flat_map(|list| list.textures.iter().flatten());
        pages.fold((0, 0), |(count, bytes), page| {
            (count + 1, bytes + page.metal_texture.allocated_size())
        })
    }

    pub(crate) fn metal_texture(&self, id: AtlasTextureId) -> Option<metal::Texture> {
        Some(self.0.lock().backend.texture(id)?.metal_texture.clone())
    }
}

pub(crate) struct MetalAtlasFrame {
    atlas: Arc<MetalAtlas>,
    id: u64,
}

impl Drop for MetalAtlasFrame {
    fn drop(&mut self) {
        let mut state = self.atlas.0.lock();
        let textures = &mut state.backend;
        textures.in_flight_frames.remove(&self.id);
        let oldest_in_flight = textures.in_flight_frames.first().copied();
        while textures
            .retired_tiles
            .front()
            .is_some_and(|(last_reader, _, _)| oldest_in_flight.is_none_or(|id| id > *last_reader))
        {
            let (_, page, allocation) = textures.retired_tiles.pop_front().unwrap();
            textures.recycle(page, allocation);
        }
    }
}

struct MetalAtlasTextures {
    device: AssertSend<Device>,
    supports_shared_storage: bool,
    monochrome_textures: AtlasTextureList<MetalAtlasTexture>,
    polychrome_textures: AtlasTextureList<MetalAtlasTexture>,
    last_tile: u32,
    live_tiles: FxHashMap<u32, TileAllocation>,
    last_frame: u64,
    in_flight_frames: BTreeSet<u64>,
    retired_tiles: VecDeque<(u64, AtlasTextureId, AllocId)>,
}

pub(crate) struct TileAllocation {
    id: AllocId,
    bounds: Bounds<DevicePixels>,
}

impl TileAllocation {
    pub(crate) fn contain_crop(&self, crop: Bounds<DevicePixels>) -> Bounds<DevicePixels> {
        fn axis(
            origin: DevicePixels,
            extent: DevicePixels,
            tile_origin: DevicePixels,
            tile_extent: DevicePixels,
        ) -> (DevicePixels, DevicePixels) {
            let end = tile_origin.0 + tile_extent.0;
            let first = origin.0.clamp(tile_origin.0, end - 1);
            (
                DevicePixels(first),
                DevicePixels(extent.0.clamp(1, end - first)),
            )
        }

        // GPUI can round a visible crop to zero texels at the exclusive end.
        let (x, width) = axis(
            crop.origin.x,
            crop.size.width,
            self.bounds.origin.x,
            self.bounds.size.width,
        );
        let (y, height) = axis(
            crop.origin.y,
            crop.size.height,
            self.bounds.origin.y,
            self.bounds.size.height,
        );
        Bounds {
            origin: Point { x, y },
            size: Size { width, height },
        }
    }
}

impl PlatformAtlas for MetalAtlas {
    fn get_or_insert_with<'a>(
        &self,
        key: AtlasKey,
        build: &mut dyn FnMut() -> Result<Option<(Size<DevicePixels>, Cow<'a, [u8]>)>>,
    ) -> Result<Option<AtlasTile>> {
        self.0.lock().get_or_insert_with(key, build)
    }

    fn remove(&self, key: &AtlasKey) {
        self.0.lock().remove(key);
    }
}

impl AtlasBackend for MetalAtlasTextures {
    fn insert(
        &mut self,
        kind: AtlasTextureKind,
        size: Size<DevicePixels>,
        bytes: &[u8],
    ) -> Result<AtlasTile> {
        let id = self
            .last_tile
            .checked_add(1)
            .context("atlas tile IDs exhausted")?;
        let (tile, allocation) = self
            .allocate(size, kind, TileId(id))
            .context("failed to allocate")?;
        let texture = self
            .texture(tile.texture_id)
            .context("allocated tile refers to a missing texture")?;
        texture.upload(tile.bounds, bytes);
        self.last_tile = id;
        self.live_tiles.insert(
            id,
            TileAllocation {
                id: allocation,
                bounds: tile.bounds,
            },
        );
        Ok(tile)
    }

    fn remove(&mut self, tile: AtlasTile) {
        let allocation = self.live_tiles.remove(&tile.tile_id.0).unwrap().id;
        if self.in_flight_frames.is_empty() {
            self.recycle(tile.texture_id, allocation);
        } else {
            self.retired_tiles
                .push_back((self.last_frame, tile.texture_id, allocation));
        }
    }
}

impl MetalAtlasTextures {
    fn recycle(&mut self, id: AtlasTextureId, allocation: AllocId) {
        let textures = match id.kind {
            AtlasTextureKind::Monochrome => &mut self.monochrome_textures,
            AtlasTextureKind::Polychrome => &mut self.polychrome_textures,
            AtlasTextureKind::Subpixel => unreachable!(),
        };
        let slot = &mut textures.textures[id.index as usize];
        let texture = slot.as_mut().unwrap();
        texture.allocator.deallocate(allocation);
        if texture.allocator.is_empty() {
            *slot = None;
            textures.free_list.push(id.index as usize);
        }
    }

    fn allocate(
        &mut self,
        size: Size<DevicePixels>,
        texture_kind: AtlasTextureKind,
        tile_id: TileId,
    ) -> Option<(AtlasTile, AllocId)> {
        {
            let textures = match texture_kind {
                AtlasTextureKind::Monochrome => &mut self.monochrome_textures,
                AtlasTextureKind::Polychrome => &mut self.polychrome_textures,
                AtlasTextureKind::Subpixel => unreachable!(),
            };

            if let Some(tile) = textures
                .iter_mut()
                .rev()
                .find_map(|texture| texture.allocate(size, tile_id))
            {
                return Some(tile);
            }
        }

        let texture = self.push_texture(size, texture_kind);
        texture.allocate(size, tile_id)
    }

    fn push_texture(
        &mut self,
        min_size: Size<DevicePixels>,
        kind: AtlasTextureKind,
    ) -> &mut MetalAtlasTexture {
        const DEFAULT_ATLAS_SIZE: Size<DevicePixels> = Size {
            width: DevicePixels(1024),
            height: DevicePixels(1024),
        };
        // Max texture size on all modern Apple GPUs. Anything bigger than that crashes in validateWithDevice.
        const MAX_ATLAS_SIZE: Size<DevicePixels> = Size {
            width: DevicePixels(16384),
            height: DevicePixels(16384),
        };
        let size = min_size.min(&MAX_ATLAS_SIZE).max(&DEFAULT_ATLAS_SIZE);
        let texture_descriptor = metal::TextureDescriptor::new();
        texture_descriptor.set_width(size.width.into());
        texture_descriptor.set_height(size.height.into());
        let pixel_format;
        let usage;
        match kind {
            AtlasTextureKind::Monochrome => {
                pixel_format = metal::MTLPixelFormat::A8Unorm;
                usage = metal::MTLTextureUsage::ShaderRead;
            }
            AtlasTextureKind::Polychrome => {
                pixel_format = metal::MTLPixelFormat::BGRA8Unorm;
                usage = metal::MTLTextureUsage::ShaderRead;
            }
            AtlasTextureKind::Subpixel => unreachable!(),
        }
        texture_descriptor.set_pixel_format(pixel_format);
        texture_descriptor.set_usage(usage);
        // Shared memory mode can be used only on Apple GPU families
        // https://developer.apple.com/documentation/metal/mtlresourceoptions/storagemodeshared
        texture_descriptor.set_storage_mode(if self.supports_shared_storage {
            metal::MTLStorageMode::Shared
        } else {
            metal::MTLStorageMode::Managed
        });
        let metal_texture = self.device.new_texture(&texture_descriptor);

        let texture_list = match kind {
            AtlasTextureKind::Monochrome => &mut self.monochrome_textures,
            AtlasTextureKind::Polychrome => &mut self.polychrome_textures,
            AtlasTextureKind::Subpixel => unreachable!(),
        };

        let index = texture_list.free_list.pop();

        let atlas_texture = MetalAtlasTexture {
            id: AtlasTextureId {
                index: index.unwrap_or(texture_list.textures.len()) as u32,
                kind,
            },
            allocator: AtlasAllocator::new(size_to_etagere(size)),
            metal_texture: AssertSend(metal_texture),
        };

        if let Some(ix) = index {
            texture_list.textures[ix] = Some(atlas_texture);
            texture_list.textures.get_mut(ix)
        } else {
            texture_list.textures.push(Some(atlas_texture));
            texture_list.textures.last_mut()
        }
        .unwrap()
        .as_mut()
        .unwrap()
    }

    fn texture(&self, id: AtlasTextureId) -> Option<&MetalAtlasTexture> {
        let textures = match id.kind {
            AtlasTextureKind::Monochrome => &self.monochrome_textures,
            AtlasTextureKind::Polychrome => &self.polychrome_textures,
            AtlasTextureKind::Subpixel => unreachable!(),
        };
        textures.textures.get(id.index as usize)?.as_ref()
    }
}

struct MetalAtlasTexture {
    id: AtlasTextureId,
    allocator: AtlasAllocator,
    metal_texture: AssertSend<metal::Texture>,
}

impl MetalAtlasTexture {
    fn allocate(
        &mut self,
        size: Size<DevicePixels>,
        tile_id: TileId,
    ) -> Option<(AtlasTile, AllocId)> {
        let allocation = self.allocator.allocate(size_to_etagere(size))?;
        let tile = AtlasTile {
            texture_id: self.id,
            tile_id,
            bounds: Bounds {
                origin: point_from_etagere(allocation.rectangle.min),
                size,
            },
            padding: 0,
        };
        Some((tile, allocation.id))
    }

    fn upload(&self, bounds: Bounds<DevicePixels>, bytes: &[u8]) {
        let region = metal::MTLRegion::new_2d(
            bounds.origin.x.into(),
            bounds.origin.y.into(),
            bounds.size.width.into(),
            bounds.size.height.into(),
        );
        self.metal_texture.replace_region(
            region,
            0,
            bytes.as_ptr() as *const _,
            bounds.size.width.to_bytes(self.bytes_per_pixel()) as u64,
        );
    }

    fn bytes_per_pixel(&self) -> u8 {
        use metal::MTLPixelFormat::*;
        match self.metal_texture.pixel_format() {
            A8Unorm | R8Unorm => 1,
            RGBA8Unorm | BGRA8Unorm => 4,
            _ => unimplemented!(),
        }
    }
}

fn size_to_etagere(size: Size<DevicePixels>) -> etagere::Size {
    etagere::Size::new(size.width.into(), size.height.into())
}

fn point_from_etagere(value: etagere::Point) -> Point<DevicePixels> {
    Point {
        x: DevicePixels::from(value.x),
        y: DevicePixels::from(value.y),
    }
}

#[derive(Deref, DerefMut)]
struct AssertSend<T>(T);

unsafe impl<T> Send for AssertSend<T> {}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::PlatformAtlas;
    use std::borrow::Cow;

    fn create_atlas() -> Option<MetalAtlas> {
        let device = metal::Device::system_default()?;
        Some(MetalAtlas::new(device, true))
    }

    fn make_image_key(image_id: usize, frame_index: usize) -> AtlasKey {
        AtlasKey::Image(gpui::RenderImageParams {
            image_id: gpui::ImageId(image_id),
            frame_index,
        })
    }

    fn insert_tile(atlas: &MetalAtlas, key: AtlasKey, size: Size<DevicePixels>) -> AtlasTile {
        atlas
            .get_or_insert_with(key, &mut || {
                let byte_count = (size.width.0 as usize) * (size.height.0 as usize) * 4;
                Ok(Some((size, Cow::Owned(vec![0u8; byte_count]))))
            })
            .expect("allocation should succeed")
            .expect("callback returns Some")
    }

    #[test]
    fn test_remove_clears_stale_keys_from_tiles_by_key() {
        let Some(atlas) = create_atlas() else {
            return;
        };

        let small = Size {
            width: DevicePixels(64),
            height: DevicePixels(64),
        };

        let key_a = make_image_key(1, 0);
        let key_b = make_image_key(2, 0);
        let key_c = make_image_key(3, 0);

        let tile_a = insert_tile(&atlas, key_a.clone(), small);
        let tile_b = insert_tile(&atlas, key_b.clone(), small);
        let tile_c = insert_tile(&atlas, key_c.clone(), small);

        assert_eq!(tile_a.texture_id, tile_b.texture_id);
        assert_eq!(tile_b.texture_id, tile_c.texture_id);

        // Remove A: texture still has B and C, so it stays.
        // The key for A must be removed from tiles_by_key.
        atlas.remove(&key_a);

        // Remove B: texture still has C.
        atlas.remove(&key_b);

        // Remove C: texture becomes unreferenced and is deleted.
        atlas.remove(&key_c);

        // Re-inserting A must allocate a fresh tile on a new texture,
        // NOT return a stale tile referencing the deleted texture.
        let tile_a2 = insert_tile(&atlas, key_a, small);

        // The texture must actually exist — this would panic before the fix.
        assert!(atlas.metal_texture(tile_a2.texture_id).is_some());
    }

    #[test]
    fn test_metal_texture_is_none_after_last_tile_removed() {
        let Some(atlas) = create_atlas() else {
            return;
        };

        let key = make_image_key(1, 0);
        let tile = insert_tile(
            &atlas,
            key.clone(),
            Size {
                width: DevicePixels(64),
                height: DevicePixels(64),
            },
        );
        assert!(atlas.metal_texture(tile.texture_id).is_some());

        // A scene built before the removal may still carry `tile`; looking its
        // texture up must report the gap instead of panicking.
        atlas.remove(&key);
        assert!(atlas.metal_texture(tile.texture_id).is_none());
    }

    #[test]
    fn test_remove_deallocates_tile_space_for_reuse() {
        let Some(atlas) = create_atlas() else {
            return;
        };

        let small = Size {
            width: DevicePixels(64),
            height: DevicePixels(64),
        };
        let big = Size {
            width: DevicePixels(700),
            height: DevicePixels(700),
        };

        let keeper_key = make_image_key(1, 0);
        let big_key_a = make_image_key(2, 0);
        let big_key_b = make_image_key(3, 0);

        let keeper_tile = insert_tile(&atlas, keeper_key, small);
        let tile_a = insert_tile(&atlas, big_key_a.clone(), big);
        assert_eq!(keeper_tile.texture_id, tile_a.texture_id);

        atlas.remove(&big_key_a);
        let tile_b = insert_tile(&atlas, big_key_b, big);
        assert_eq!(tile_b.texture_id, keeper_tile.texture_id);
    }

    #[test]
    fn test_remove_nonexistent_key_is_noop() {
        let Some(atlas) = create_atlas() else {
            return;
        };
        let key = make_image_key(999, 0);
        atlas.remove(&key);
    }
}
