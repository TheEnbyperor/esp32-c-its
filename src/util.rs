use alloc::string::ToString;
use core::fmt::Write;

pub struct HexSlice<'a>(&'a [u8]);

impl<'a> HexSlice<'a> {
    pub fn new<T>(data: &'a T) -> HexSlice<'a>
    where
        T: ?Sized + AsRef<[u8]> + 'a,
    {
        HexSlice(data.as_ref())
    }
}

impl core::fmt::Display for HexSlice<'_> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        for byte in self.0 {
            write!(f, "{:02X}", byte)?;
        }
        Ok(())
    }
}

pub struct PrintlnLogger;
impl log::Log for PrintlnLogger {
    fn enabled(&self, _: &log::Metadata) -> bool {
        true
    }

    fn log(&self, record: &log::Record) {
        let level = match record.level() {
            log::Level::Error => b"\x1b[31mERROR\x1b[0m ",
            log::Level::Warn => b"\x1b[33mWARN\x1b[0m  ",
            log::Level::Info => b"\x1b[32mINFO\x1b[0m  ",
            log::Level::Debug => b"\x1b[36mDEBUG\x1b[0m ",
            log::Level::Trace => b"\x1b[36mTRACE\x1b[0m ",
        };
        let mut msg = level.to_vec();
        msg.extend(record.args().to_string().as_bytes());
        msg.push(10);
        let _ = crate::SERIAL_TX.try_send(msg.into());
    }

    fn flush(&self) {}
}

static LOGGER: PrintlnLogger = PrintlnLogger;

pub unsafe fn setup_logger() {
    let _ = log::set_logger_racy(&LOGGER);
}

pub unsafe fn init_heap() {
    fn add_region<const N: usize>(region: &'static mut core::mem::MaybeUninit<[u8; N]>) {
        unsafe {
            esp_alloc::HEAP.add_region(esp_alloc::HeapRegion::new(
                region.as_mut_ptr() as *mut u8,
                N,
                esp_alloc::MemoryCapability::Internal.into(),
            ));
        }
    }

    static mut HEAP1: core::mem::MaybeUninit<[u8; 128 * 1024]> = core::mem::MaybeUninit::uninit();
    #[link_section = ".dram2_uninit"]
    static mut HEAP2: core::mem::MaybeUninit<[u8; 64 * 1024]> = core::mem::MaybeUninit::uninit();

    add_region(unsafe { &mut HEAP1 });
    add_region(&mut HEAP2);
}

fn is_valid_ram_address(address: u32) -> bool {
    memory_range!("DRAM").contains(&address)
}

#[cfg(target_arch = "riscv32")]
mod arch {
    pub(super) const RA_OFFSET: usize = 4;

    /// Get an array of backtrace addresses.
    ///
    /// This needs `force-frame-pointers` enabled.
    #[inline(never)]
    #[cold]
    pub fn backtrace() -> super::Backtrace {
        let fp = unsafe {
            let mut _tmp: u32;
            core::arch::asm!("mv {0}, x8", out(reg) _tmp);
            _tmp
        };

        backtrace_internal(fp, 2)
    }

    pub(crate) fn backtrace_internal(fp: u32, suppress: u32) -> super::Backtrace {
        let mut result = super::Backtrace(heapless::Vec::new());

        let mut fp = fp;
        let mut suppress = suppress;

        if !super::is_valid_ram_address(fp) {
            return result;
        }

        while !result.0.is_full() {
            // RA/PC
            let address = unsafe { (fp as *const u32).offset(-1).read_volatile() };
            // next FP
            fp = unsafe { (fp as *const u32).offset(-2).read_volatile() };

            if address == 0 {
                break;
            }

            if !super::is_valid_ram_address(fp) {
                break;
            }

            if suppress == 0 {
                _ = result.0.push(super::BacktraceFrame {
                    pc: address as usize,
                });
            } else {
                suppress -= 1;
            }
        }

        result
    }
}

const MAX_BACKTRACE_ADDRESSES: usize = 10;

#[derive(Clone)]
pub struct Backtrace(pub(crate) heapless::Vec<BacktraceFrame, MAX_BACKTRACE_ADDRESSES>);

impl Backtrace {
    /// Captures a stack backtrace.
    #[inline]
    pub fn capture() -> Self {
        arch::backtrace()
    }

    /// Returns the backtrace frames as a slice.
    #[inline]
    pub fn frames(&self) -> &[BacktraceFrame] {
        &self.0
    }
}

#[derive(Clone)]
pub struct BacktraceFrame {
    pub(crate) pc: usize,
}

impl BacktraceFrame {
    pub fn program_counter(&self) -> usize {
        self.pc - arch::RA_OFFSET
    }
}

#[panic_handler]
fn panic_handler(info: &core::panic::PanicInfo) -> ! {
    let usb_device = unsafe { esp_hal::peripherals::USB_DEVICE::steal() };
    let mut serial = esp_hal::usb_serial_jtag::UsbSerialJtag::new(usb_device);
    serial.write_str("====================== PANIC ======================\n").unwrap();
    serial.write_fmt(format_args!("{}\n", info)).unwrap();
    serial.flush_tx().unwrap();
    serial.write_str("Backtrace:\n").unwrap();

    let backtrace = Backtrace::capture();
    for frame in backtrace.frames() {
        serial.write_fmt(format_args!("0x{:x}\n", frame.program_counter())).unwrap();
    }
    serial.flush_tx().unwrap();

    #[cfg(any(feature = "esp32", feature = "esp32s3"))]
    {
        #[cfg(feature = "esp32")]
        mod regs {
            const OPTIONS0: *mut u32 = 0x3ff48000 as *mut u32;
            const SW_CPU_STALL: *mut u32 = 0x3ff480ac as *mut u32;
        }

        #[cfg(feature = "esp32s3")]
        mod regs {
            const OPTIONS0: *mut u32 = 0x60008000 as *mut u32;
            const SW_CPU_STALL: *mut u32 = 0x600080bc as *mut u32;
        }

        unsafe {
            regs::OPTIONS0.write_volatile(regs::OPTIONS0.read_volatile() & !(0b1111) | 0b1010);
            regs::SW_CPU_STALL.write_volatile(
                regs::SW_CPU_STALL.read_volatile() & !(0b111111 << 20) & !(0b111111 << 26)
                    | (0x21 << 20)
                    | (0x21 << 26),
            );
        }
    }

    loop {}
}
