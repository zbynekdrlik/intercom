//! The program's Vulkan device, and its own copies of the pictures on it. `card-encode` takes a
//! picture out of a share for one encoder only, and there are two streams: so each picture is copied
//! here once for each stream, scaled on the way, and the encoders read the copies.

use std::time::Duration;

use anyhow::{anyhow, Context};
use card_encode::vulkan::{EncodeDevice, Requirements};
use card_share::vulkan::ash::{self, vk};
use card_share::vulkan::{shapes, CardDevice, CardPictures, Plane, REQUIRED_EXTENSIONS};
use card_share::{Picture, PixelFormat, ShareReader, ShareSpec, MIN_SLOTS};

/// More than a copy takes on a busy card. Past it the driver hangs.
const COPY_WITHIN: Duration = Duration::from_secs(2);

/// vswitcher draws on the NVIDIA card, and its pictures can be opened on no other one.
const NVIDIA: u32 = 0x10de;

/// The cards vswitcher can be drawing on, of all with their vendors.
fn vswitchers<T>(cards: Vec<(u32, T)>) -> Vec<T> {
    let nvidia = cards.into_iter().filter(|(vendor, _)| *vendor == NVIDIA);
    nvidia.map(|(_, card)| card).collect()
}

/// The program's Vulkan device. It lives until the process ends.
pub struct Card {
    pub share: CardDevice,
    pub encode: EncodeDevice,
    device: ash::Device,
    /// For the copies. The encoder has a queue of its own.
    queue: vk::Queue,
    family: u32,
    commands: vk::CommandBuffer,
    fence: vk::Fence,
    memories: vk::PhysicalDeviceMemoryProperties,
    _instance: ash::Instance,
    _entry: ash::Entry,
}

impl Card {
    /// The first of vswitcher's cards that writes H.264.
    pub fn open() -> anyhow::Result<Self> {
        // SAFETY: the system's Vulkan loader; every handle below comes from the call before, and
        // all of them live until the process ends: nothing here is ever destroyed.
        unsafe {
            let entry = ash::Entry::load().context("no Vulkan on this machine (libvulkan.so.1)")?;
            let app = vk::ApplicationInfo::default().api_version(vk::API_VERSION_1_2);
            let info = vk::InstanceCreateInfo::default().application_info(&app);
            let instance = entry
                .create_instance(&info, None)
                .context("no Vulkan driver")?;
            let mut why = anyhow!("no NVIDIA card");
            let cards: Vec<_> = instance
                .enumerate_physical_devices()?
                .into_iter()
                .map(|p| (instance.get_physical_device_properties(p).vendor_id, p))
                .collect();
            for physical in vswitchers(cards) {
                let needs = match Requirements::of(&instance, physical) {
                    Ok(needs) => needs,
                    Err(e) => {
                        why = anyhow!("no card that encodes: {e}");
                        continue;
                    }
                };
                let device = device(&instance, physical, &needs)?;
                let share = CardDevice::new(&instance, physical, &device)?;
                let encode = EncodeDevice::new(&instance, physical, &device, 1)?;
                let name = instance.get_physical_device_properties(physical);
                let name = name.device_name_as_c_str().unwrap_or(c"?").to_owned();
                tracing::info!(card = ?name, "the card encodes");
                let family = needs.copy_family;
                let info = vk::CommandPoolCreateInfo::default()
                    .queue_family_index(family)
                    .flags(vk::CommandPoolCreateFlags::RESET_COMMAND_BUFFER);
                let info = vk::CommandBufferAllocateInfo::default()
                    .command_pool(device.create_command_pool(&info, None)?)
                    .command_buffer_count(1);
                let commands = device.allocate_command_buffers(&info)?;
                return Ok(Self {
                    share,
                    encode,
                    queue: device.get_device_queue(family, 0),
                    family,
                    commands: commands[0],
                    fence: device.create_fence(&vk::FenceCreateInfo::default(), None)?,
                    memories: instance.get_physical_device_memory_properties(physical),
                    device,
                    _instance: instance,
                    _entry: entry,
                });
            }
            Err(why)
        }
    }

    /// Images of the program's own for one picture of this size.
    pub fn images(&self, format: PixelFormat, width: u32, height: u32) -> anyhow::Result<Images> {
        let shapes = shapes(&ShareSpec {
            width,
            height,
            format,
            slots: MIN_SLOTS,
        })?;
        let mut images = Images {
            planes: Vec::new(),
            memory: Vec::new(),
            fresh: true,
            device: self.device.clone(),
        };
        for shape in shapes {
            let info = vk::ImageCreateInfo::default()
                .image_type(vk::ImageType::TYPE_2D)
                .format(shape.format)
                .extent(shape.extent.into())
                .mip_levels(1)
                .array_layers(1)
                .samples(vk::SampleCountFlags::TYPE_1)
                .tiling(vk::ImageTiling::OPTIMAL)
                .usage(vk::ImageUsageFlags::TRANSFER_SRC | vk::ImageUsageFlags::TRANSFER_DST);
            // SAFETY: plain creation on a live device; `images` frees them, also on an error.
            unsafe {
                let image = self.device.create_image(&info, None)?;
                images.planes.push(Plane {
                    image,
                    format: shape.format,
                    extent: shape.extent,
                });
                let needs = self.device.get_image_memory_requirements(image);
                let types = &self.memories.memory_types_as_slice();
                let on_card = (0u32..)
                    .zip(types.iter())
                    .find(|(i, t)| {
                        needs.memory_type_bits & (1 << i) != 0
                            && t.property_flags
                                .contains(vk::MemoryPropertyFlags::DEVICE_LOCAL)
                    })
                    .context("no memory on the card for a picture")?;
                let info = vk::MemoryAllocateInfo::default()
                    .allocation_size(needs.size)
                    .memory_type_index(on_card.0);
                let memory = self.device.allocate_memory(&info, None)?;
                images.memory.push(memory);
                self.device.bind_image_memory(image, memory, 0)?;
            }
        }
        Ok(images)
    }

    /// Copy `picture` into each of `to`, at their size, and wait until the card has done it.
    /// `false` = the writer came round meanwhile, and the copies are worth nothing.
    ///
    /// # Safety
    /// `from` was opened on this card, `picture` is acquired by this call alone, and the card reads
    /// none of `to` any more.
    pub unsafe fn copy(
        &self,
        from: &CardPictures,
        share: &ShareReader,
        picture: &Picture,
        to: &mut [&mut Images],
    ) -> anyhow::Result<bool> {
        let (device, c) = (&self.device, self.commands);
        let general = vk::ImageLayout::GENERAL;
        let copies = vk::PipelineStageFlags::TRANSFER;
        let source = from.planes(picture);
        // SAFETY: the caller's contract. The last copy has finished (the fence below), so its
        // commands are free, and this thread alone uses the queue.
        unsafe {
            let once = vk::CommandBufferBeginInfo::default()
                .flags(vk::CommandBufferUsageFlags::ONE_TIME_SUBMIT);
            device.begin_command_buffer(c, &once)?;
            let read = vk::AccessFlags::TRANSFER_READ;
            from.record_acquire(c, picture, self.family, copies, read);
            for images in to.iter_mut() {
                if std::mem::take(&mut images.fresh) {
                    images.record_layout(c);
                }
                for (a, b) in source.iter().zip(&images.planes) {
                    let whole = vk::ImageSubresourceLayers::default()
                        .aspect_mask(vk::ImageAspectFlags::COLOR)
                        .layer_count(1);
                    let region = vk::ImageBlit::default()
                        .src_subresource(whole)
                        .src_offsets(corners(a.extent))
                        .dst_subresource(whole)
                        .dst_offsets(corners(b.extent));
                    // at exactly half the size this is the mean of each four
                    let how = vk::Filter::LINEAR;
                    device.cmd_blit_image(c, a.image, general, b.image, general, &[region], how);
                }
            }
            device.end_command_buffer(c)?;
            let commands = [c];
            let info = vk::SubmitInfo::default().command_buffers(&commands);
            device.queue_submit(self.queue, &[info], self.fence)?;
            device
                .wait_for_fences(&[self.fence], true, COPY_WITHIN.as_nanos() as u64)
                .context("the card does not finish a copy")?;
            device.reset_fences(&[self.fence])?;
        }
        Ok(share.still_valid(picture))
    }
}

fn corners(size: vk::Extent2D) -> [vk::Offset3D; 2] {
    let far = vk::Offset3D {
        x: size.width as i32,
        y: size.height as i32,
        z: 1,
    };
    [vk::Offset3D::default(), far]
}

/// One picture's images. Drop them when the card reads them no more.
pub struct Images {
    pub planes: Vec<Plane>,
    memory: Vec<vk::DeviceMemory>,
    /// Not in `GENERAL` yet.
    fresh: bool,
    device: ash::Device,
}

impl Images {
    /// # Safety
    /// `c` is being recorded.
    unsafe fn record_layout(&self, c: vk::CommandBuffer) {
        for plane in &self.planes {
            let whole = vk::ImageSubresourceRange::default()
                .aspect_mask(vk::ImageAspectFlags::COLOR)
                .level_count(1)
                .layer_count(1);
            let barrier = vk::ImageMemoryBarrier::default()
                .dst_access_mask(vk::AccessFlags::TRANSFER_WRITE)
                .old_layout(vk::ImageLayout::UNDEFINED)
                .new_layout(vk::ImageLayout::GENERAL)
                .src_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                .dst_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                .image(plane.image)
                .subresource_range(whole);
            // SAFETY: the caller's contract; nobody uses the image yet.
            unsafe {
                self.device.cmd_pipeline_barrier(
                    c,
                    vk::PipelineStageFlags::TOP_OF_PIPE,
                    vk::PipelineStageFlags::TRANSFER,
                    vk::DependencyFlags::empty(),
                    &[],
                    &[],
                    &[barrier],
                )
            };
        }
    }
}

impl Drop for Images {
    fn drop(&mut self) {
        // SAFETY: made on this device; the owner waited for the card.
        unsafe {
            for plane in &self.planes {
                self.device.destroy_image(plane.image, None);
            }
            for memory in &self.memory {
                self.device.free_memory(*memory, None);
            }
        }
    }
}

/// # Safety
/// `physical` is a card of `instance` and `needs` is its.
unsafe fn device(
    instance: &ash::Instance,
    physical: vk::PhysicalDevice,
    needs: &Requirements,
) -> anyhow::Result<ash::Device> {
    let mut names: Vec<_> = needs.extensions.iter().map(|e| e.as_ptr()).collect();
    for e in REQUIRED_EXTENSIONS {
        if !needs.extensions.contains(&e) {
            names.push(e.as_ptr());
        }
    }
    let each = [1.0; 2];
    let queues = [(needs.copy_family, 2), (needs.encode_family, 1)].map(|(family, count)| {
        vk::DeviceQueueCreateInfo::default()
            .queue_family_index(family)
            .queue_priorities(&each[..count])
    });
    let mut timeline =
        vk::PhysicalDeviceTimelineSemaphoreFeatures::default().timeline_semaphore(true);
    let mut sync = vk::PhysicalDeviceSynchronization2Features::default().synchronization2(true);
    let mut ycbcr =
        vk::PhysicalDeviceSamplerYcbcrConversionFeatures::default().sampler_ycbcr_conversion(true);
    let mut full =
        vk::PhysicalDeviceYcbcr2Plane444FormatsFeaturesEXT::default().ycbcr2plane444_formats(true);
    let info = vk::DeviceCreateInfo::default()
        .queue_create_infos(&queues)
        .enabled_extension_names(&names)
        .push_next(&mut timeline)
        .push_next(&mut sync)
        .push_next(&mut ycbcr)
        .push_next(&mut full);
    // SAFETY: the caller's contract; everything named here is what the two crates ask for.
    unsafe { instance.create_device(physical, &info, None) }.context("the card's device")
}

#[cfg(test)]
mod tests {
    use super::*;

    /// strih-snv: the Intel card in the processor comes first and encodes H.264 too, but nothing of
    /// vswitcher's can be opened on it.
    #[test]
    fn a_card_that_is_not_vswitchers_is_never_taken() {
        let cards = vec![(0x8086, "intel"), (0x10de, "nvidia"), (0x10005, "llvmpipe")];
        assert_eq!(vswitchers(cards), ["nvidia"]);
        assert!(vswitchers(vec![(0x8086, "intel")]).is_empty());
    }
}
