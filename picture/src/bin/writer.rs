//! `intercom-picture-writer <base> <name>`: stands in for vswitcher in the card's tests. Draws
//! 1920x1080 4:2:2 pictures into the share, 30 a second, until it is killed: grey, one step brighter
//! with each picture ([`LOWEST`]..), so a decoded picture says which one it was. Prints `up` once
//! its first picture is there.

use std::time::{Duration, Instant};

use anyhow::Context;
use card_share::vulkan::ash::{self, vk};
use card_share::vulkan::{CardDevice, CardWriter, REQUIRED_EXTENSIONS};
use card_share::{PixelFormat, ShareName, ShareSpec, MIN_SLOTS};

const LOWEST: u64 = 40;
const STEPS: u64 = 160;

fn main() -> anyhow::Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let [base, name] = &args[..] else {
        anyhow::bail!("intercom-picture-writer <base> <name>");
    };
    let spec = ShareSpec {
        width: 1920,
        height: 1080,
        format: PixelFormat::Yuv422,
        slots: MIN_SLOTS,
    };
    // SAFETY: plain Vulkan set-up on the system's loader. Every handle comes from the call before,
    // is used by this thread only and lives until the process ends.
    unsafe {
        let entry = ash::Entry::load().context("libvulkan.so.1")?;
        let app = vk::ApplicationInfo::default().api_version(vk::API_VERSION_1_2);
        let info = vk::InstanceCreateInfo::default().application_info(&app);
        let instance = entry.create_instance(&info, None)?;
        let physical = instance
            .enumerate_physical_devices()?
            .into_iter()
            .find(|p| instance.get_physical_device_properties(*p).vendor_id == 0x10de)
            .context("an NVIDIA card")?;
        let family = instance
            .get_physical_device_queue_family_properties(physical)
            .iter()
            .position(|f| f.queue_flags.contains(vk::QueueFlags::GRAPHICS))
            .context("a queue that draws")? as u32;
        let queues = [vk::DeviceQueueCreateInfo::default()
            .queue_family_index(family)
            .queue_priorities(&[1.0])];
        let names = REQUIRED_EXTENSIONS.map(|e| e.as_ptr());
        let mut timeline =
            vk::PhysicalDeviceTimelineSemaphoreFeatures::default().timeline_semaphore(true);
        let info = vk::DeviceCreateInfo::default()
            .queue_create_infos(&queues)
            .enabled_extension_names(&names)
            .push_next(&mut timeline);
        let device = instance.create_device(physical, &info, None)?;
        let queue = device.get_device_queue(family, 0);
        let info = vk::CommandPoolCreateInfo::default()
            .queue_family_index(family)
            .flags(vk::CommandPoolCreateFlags::RESET_COMMAND_BUFFER);
        let pool = device.create_command_pool(&info, None)?;
        let info = vk::CommandBufferAllocateInfo::default()
            .command_pool(pool)
            .command_buffer_count(spec.slots as u32);
        let commands = device.allocate_command_buffers(&info)?;

        let card = CardDevice::new(&instance, physical, &device)?;
        let mut writer = CardWriter::bind(&card, &ShareName::under(base, name)?, &spec, None)?;
        let mut last = vec![0; spec.slots];
        let start = Instant::now();
        let mut n = 0u64;
        loop {
            n += 1;
            let due = start + Duration::from_nanos(1_000_000_000 / 30) * n as u32;
            std::thread::sleep(due.saturating_duration_since(Instant::now()));
            let drawing = writer.begin();
            let (slot, signal) = (drawing.slot(), drawing.signal());
            anyhow::ensure!(
                writer.wait_finished(last[slot], Duration::from_secs(5))?,
                "the card does not finish"
            );
            last[slot] = signal;
            let c = commands[slot];
            let once = vk::CommandBufferBeginInfo::default()
                .flags(vk::CommandBufferUsageFlags::ONE_TIME_SUBMIT);
            device.begin_command_buffer(c, &once)?;
            writer.record_begin(c, &drawing);
            let grey = (LOWEST + n % STEPS) as f32 / 255.0;
            for (plane, value) in drawing.planes().iter().zip([grey, 128.0 / 255.0]) {
                let colour = vk::ClearColorValue {
                    float32: [value; 4],
                };
                let whole = vk::ImageSubresourceRange::default()
                    .aspect_mask(vk::ImageAspectFlags::COLOR)
                    .level_count(1)
                    .layer_count(1);
                let general = vk::ImageLayout::GENERAL;
                device.cmd_clear_color_image(c, plane.image, general, &colour, &[whole]);
            }
            writer.record_end(c, &drawing, family);
            device.end_command_buffer(c)?;
            let (buffers, signals, values) = ([c], [writer.timeline()], [signal]);
            let mut at =
                vk::TimelineSemaphoreSubmitInfo::default().signal_semaphore_values(&values);
            let info = vk::SubmitInfo::default()
                .command_buffers(&buffers)
                .signal_semaphores(&signals)
                .push_next(&mut at);
            device.queue_submit(queue, &[info], vk::Fence::null())?;
            writer.commit(drawing, n as i64 * 1000)?;
            if n == 1 {
                println!("up");
            }
        }
    }
}
