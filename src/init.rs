use core::mem::MaybeUninit;
use embassy_executor::Spawner;
use embedded_storage::ReadStorage;
use esp_hal::interrupt::software::SoftwareInterruptControl;
use rand_chacha::rand_core::SeedableRng;
use static_cell::StaticCell;

esp_bootloader_esp_idf::esp_app_desc!();

pub static mut RAND: MaybeUninit<esp_hal::rng::Rng> = MaybeUninit::uninit();

static SERIAL_TX: StaticCell<esp_hal::usb_serial_jtag::UsbSerialJtagTx<esp_hal::Async>> = StaticCell::new();
static SERIAL_RX: StaticCell<esp_hal::usb_serial_jtag::UsbSerialJtagRx<esp_hal::Async>> = StaticCell::new();
static FLASH: StaticCell<esp_storage::FlashStorage> = StaticCell::new();
static LFS_PT: StaticCell<esp_bootloader_esp_idf::partitions::PartitionEntry> = StaticCell::new();
static LFS_STORAGE: StaticCell<crate::storage::LfsFlash<
    esp_bootloader_esp_idf::partitions::FlashRegion<esp_storage::FlashStorage>
>> = StaticCell::new();
static LFS_ALLOC: StaticCell<littlefs2::fs::Allocation<crate::storage::LfsFlash<
    esp_bootloader_esp_idf::partitions::FlashRegion<esp_storage::FlashStorage>
>>> = StaticCell::new();

static mut PT_MEM: [u8; esp_bootloader_esp_idf::partitions::PARTITION_TABLE_MAX_LEN] =
    [0u8; esp_bootloader_esp_idf::partitions::PARTITION_TABLE_MAX_LEN];

#[esp_rtos::main]
async fn main(spawner: Spawner) -> ! {
    let hal_config = esp_hal::Config::default()
        .with_cpu_clock(esp_hal::clock::CpuClock::max());
    let peripherals = esp_hal::init(hal_config);

    let timg0 = esp_hal::timer::timg::TimerGroup::new(peripherals.TIMG0);
    let swints = SoftwareInterruptControl::new(peripherals.SW_INTERRUPT);
    esp_rtos::start(timg0.timer0, swints.software_interrupt0);

    let mut serial = esp_hal::usb_serial_jtag::UsbSerialJtag::new(peripherals.USB_DEVICE);
    let (serial_rx, serial_tx) = serial.into_async().split();
    let serial_tx = SERIAL_TX.init(serial_tx);
    let serial_rx = SERIAL_RX.init(serial_rx);

    spawner.spawn(serial_writer(serial_tx).unwrap());
    crate::SERIAL_TX.send(b"BOOTING\n".into()).await;

    unsafe {
        crate::util::init_heap();
        crate::util::setup_logger();
        log::set_max_level_racy(log::LevelFilter::Debug);
    }

    info!("Seeding RNG");
    let mut esp_rng = esp_hal::rng::Rng::new();
    unsafe {
        RAND = MaybeUninit::new(esp_rng.clone());
    }
    let rng = rand_chacha::ChaCha12Rng::from_rng(&mut esp_rng);
    *crate::RAND.lock().await = MaybeUninit::new(rng);

    info!("Initializing crypto");
    crate::ecc::init();

    let flash = FLASH.init(esp_storage::FlashStorage::new(peripherals.FLASH));
    info!("Flash size: {}", flash.capacity());

    let pt = unsafe {
        esp_bootloader_esp_idf::partitions::read_partition_table(flash, &mut PT_MEM).unwrap()
    };

    info!("=== Partition table ===");
    for i in 0..pt.len() {
        let raw = pt.get_partition(i).unwrap();
        info!("{:08X}-{:08X} {}: type={:?}, read_only={}, encrypted={}", raw.offset(), raw.offset() + raw.len(), raw.label_as_str(), raw.partition_type(), raw.is_read_only(), raw.is_encrypted());
    }
    info!("=======================");

    info!("{:?}", pt
        .find_partition(esp_bootloader_esp_idf::partitions::PartitionType::Data(
            esp_bootloader_esp_idf::partitions::DataPartitionSubType::LittleFs,
        )));
    let lfs = LFS_PT.init(pt
        .find_partition(esp_bootloader_esp_idf::partitions::PartitionType::Data(
            esp_bootloader_esp_idf::partitions::DataPartitionSubType::LittleFs,
        ))
        .unwrap()
        .unwrap());
    assert_eq!(lfs.len() as usize, crate::storage::PARTITION_LEN);
    let lfs_partition = lfs.as_embedded_storage(flash);

    info!("Initialising filesystem");
    let storage = LFS_STORAGE.init(crate::storage::LfsFlash(lfs_partition));
    let alloc = LFS_ALLOC.init(littlefs2::fs::Filesystem::allocate());
    let fs = littlefs2::fs::Filesystem::mount_or_else(alloc, storage, |_, s, _| {
        info!("Formatting filesystem");
        littlefs2::fs::Filesystem::format(s)
    }).unwrap();
    *crate::FS.0.lock().await = MaybeUninit::new(fs);
    info!("Filesystem mounted");

    let sha = esp_hal::sha::Sha::new(peripherals.SHA);
    *crate::SHA.lock().await = MaybeUninit::new(sha);

    let aes = esp_hal::aes::Aes::new(peripherals.AES);
    *crate::AES.lock().await = MaybeUninit::new(aes);

    let (wifi_controller, wifi_interfaces) = esp_radio::wifi::new(
        peripherals.WIFI,
        esp_radio::wifi::ControllerConfig::default()
            .with_country_info(esp_radio::wifi::CountryInfo::from(*b"DE"))
    ).unwrap();

    let mac = c_its::ieee80211::mac_parser::MACAddress::new(wifi_interfaces.station.mac_address());
    spawner.spawn(crate::wifi::main(wifi_controller, wifi_interfaces).unwrap());
    spawner.spawn(crate::main(mac).unwrap());
    spawner.spawn(crate::gps(peripherals.UART1, peripherals.GPIO3, peripherals.GPIO2).unwrap());

    info!("STARTUP COMPLETE");

    loop {
        embassy_time::Timer::after_secs(1).await;
    }
}

#[embassy_executor::task]
pub async fn serial_writer(tx: &'static mut esp_hal::usb_serial_jtag::UsbSerialJtagTx<'static, esp_hal::Async>) {
    use embedded_io_async::Write;
    loop {
        let msg = crate::SERIAL_TX.receive().await;
        tx.write_all(&msg).await.unwrap();
    }
}
