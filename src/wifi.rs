#![allow(non_camel_case_types)]
#![allow(non_snake_case)]
#![allow(non_upper_case_globals)]

use core::ffi::c_void;

use core::mem::size_of;
use core::ops::Deref;
use esp_wifi_sys_esp32c5::include::*;

extern "C" {
    fn ieee80211_raw_frame_sanity_check(
        ifx: wifi_interface_t,
        buffer: *const c_void,
        len: i32,
        en_sys_seq: bool,
    ) -> esp_err_t;
    fn ieee80211_post_hmac_tx(ebuf: *mut c_void) -> esp_err_t;
    fn ic_ebuf_alloc(packet: *const c_void, unknown: u32, len: u32) -> *mut x_ebuf_t;
    fn ic_get_default_sched() -> *mut c_void;
    static mut g_osi_funcs_p: *mut wifi_osi_funcs_t;
    static mut g_wifi_global_lock: *mut c_void;
    fn phy_change_channel(_: core::ffi::c_int, _: core::ffi::c_int, _: core::ffi::c_int, _: core::ffi::c_int) -> ();
    fn phy_11p_set(_: core::ffi::c_int, _: core::ffi::c_int) -> ();
}

#[embassy_executor::task]
pub async fn main(mut wifi_controller: esp_radio::wifi::WifiController<'static>, wifi_interfaces: esp_radio::wifi::Interfaces<'static>) {
    use c_its::ieee80211::scroll::ctx::TryIntoCtx;

    let mut seq: u16 = 0;
    let mac = c_its::ieee80211::mac_parser::MACAddress::new(wifi_interfaces.station.mac_address());
    wifi_controller.set_config(&esp_radio::wifi::Config::Station(esp_radio::wifi::sta::StationConfig::default())).unwrap();
    unsafe { phy_11p_set(1, 0); }
    wifi_controller.set_channel(140, esp_radio::wifi::SecondaryChannel::None).unwrap();
    unsafe { phy_change_channel(5900, 1, 0, 0); }
    loop {
        let tx_pkt = crate::WIFI_TX.receive().await;
        let frame = c_its::ieee80211::data_frame::DataFrame {
            header: c_its::ieee80211::data_frame::header::DataFrameHeader {
                subtype: c_its::ieee80211::common::DataFrameSubtype::QoSData,
                fcf_flags: c_its::ieee80211::common::FCFFlags::new(),
                duration: 0,
                address_1: c_its::WILDCARD_MAC_ADDRESS,
                address_2: mac,
                address_3: c_its::WILDCARD_MAC_ADDRESS,
                address_4: None,
                qos: Some([0x20, 0x00]),
                ht_control: None,
                sequence_control: c_its::ieee80211::common::SequenceControl::new()
                    .with_fragment_number(0)
                    .with_sequence_number(seq),
            },
            payload: Some(tx_pkt.deref()),
            _phantom: core::marker::PhantomData,
        };
        let mut frame_data = vec![0u8; frame.length_in_bytes()];
        frame.try_into_ctx(&mut frame_data, false).unwrap();

        let mut config = esp_wifi_sys_esp32c5::include::wifi_tx_rate_config_t {
            phymode: esp_wifi_sys_esp32c5::include::wifi_phy_mode_t_WIFI_PHY_MODE_11A,
            rate: esp_wifi_sys_esp32c5::include::wifi_phy_rate_t_WIFI_PHY_RATE_12M,
            ersu: false,
            dcm: false,
        };
        unsafe {
            esp_wifi_80211_tx_custom(
                esp_wifi_sys_esp32c5::include::wifi_interface_t_WIFI_IF_STA,
                frame_data.as_ptr() as *const core::ffi::c_void, frame_data.len() as i32,
                true, &mut config, esp_wifi_sys_esp32c5::include::wifi_band_t_WIFI_BAND_5G,
                esp_wifi_sys_esp32c5::include::wifi_bandwidth_t_WIFI_BW20,
            );
        }
        info!("SEND");
        seq = (seq + 1) % 4096;
    }
}

#[repr(C)]
#[derive(Copy, Clone)]
pub struct x_eb_txdesc_t_2c_bytes {
    pub field_2c: u8,
    pub field_2d: u8,
    pub field_2e: u8,
    pub field_2f: u8,
}

#[repr(C)]
#[derive(Copy, Clone)]
pub union x_eb_txdesc_t_2c {
    pub field_2c_32: u32,
    pub bytes: x_eb_txdesc_t_2c_bytes,
}

#[repr(C)]
#[derive(Copy, Clone)]
pub struct x_eb_txdesc_t_30_bytes {
    pub field_30: u8,
    pub field_31: u8,
    pub field_32: u8,
    pub field_33: u8,
}

#[repr(C)]
#[derive(Copy, Clone)]
pub union x_eb_txdesc_t_30 {
    pub field_30_32: u32,
    pub bytes: x_eb_txdesc_t_30_bytes,
}

#[repr(C)]
#[derive(Copy, Clone)]
pub struct x_eb_txdesc_t {
    pub flags: u32,
    pub field_4: u32,
    pub field_8: u32,
    pub rate: u8,
    pub field_d: u8,
    pub field_e: u8,
    pub field_f: u8,
    pub field_10: u32,
    pub field_14: u32,
    pub timestamp: u32,
    pub sched: *mut c_void,
    pub field_20: u32,
    pub field_24: u32,
    pub field_28: u32,
    pub field_2c: x_eb_txdesc_t_2c,
    pub field_30: x_eb_txdesc_t_30,
    pub field_34: u32,
    pub field_38: u32,
    pub field_3c: u32,
    pub field_40: u32,
    pub field_44: u32,
}

#[repr(C)]
#[derive(Copy, Clone)]
pub struct x_middle_data_t {
    pub field_40: u32,
    pub buf: *mut u8,
    pub field_48: u32,
    pub field_4c: u32,
}

#[repr(C)]
#[derive(Copy, Clone)]
pub struct x_ebuf_t {
    pub field_0: u32,
    pub ds_head: *mut x_middle_data_t,
    pub ds_tail: *mut x_middle_data_t,
    pub field_c: u16,
    pub field_e: u16,
    pub extra_data_start: u32,
    pub header_length: u16,
    pub data_length: u32,
    pub field_1c: u16,
    pub alloc_type: u8,
    pub field_1f: u8,
    pub field_20: u32,
    pub field_24: u8,
    pub field_25: u8,
    pub field_26: u8,
    pub field_27: u8,
    pub field_28: u32,
    pub field_2c: u8,
    pub field_30: u32,
    pub next_free: u32,
    pub txdesc: *mut x_eb_txdesc_t,
    pub field_3c: u16,
    pub field_3e: u8,
    pub field_3f: u8,
}

const _: [(); 0x48] = [(); size_of::<x_eb_txdesc_t>()];
const _: [(); 0x10] = [(); size_of::<x_middle_data_t>()];
const _: [(); 0x40] = [(); size_of::<x_ebuf_t>()];

pub unsafe extern "C" fn esp_wifi_80211_tx_custom(
    ifx: wifi_interface_t,
    buffer: *const c_void,
    len: i32,
    en_sys_seq: bool,
    tx_rate_config: *mut wifi_tx_rate_config_t,
    band: wifi_band_t,
    bw: wifi_bandwidth_t,
) -> esp_err_t {
    let result: esp_err_t = 0;
    let osi = g_osi_funcs_p;

    if osi.is_null() {
        return ESP_FAIL;
    }
    let lock = (*osi)._mutex_lock;
    let unlock = (*osi)._mutex_unlock;

    if let Some(f) = lock {
        f(g_wifi_global_lock);
    }

    let eb = ic_ebuf_alloc(buffer, 1, len as u32);
    if eb.is_null() {
        if let Some(f) = unlock {
            f(g_wifi_global_lock);
        }
        return ESP_ERR_NO_MEM as i32;
    }

    let eb = &mut *eb;
    let txdesc = &mut *eb.txdesc;
    eb.data_length = 0;
    eb.header_length = len as u16;
    txdesc.flags |= 0x4000;
    txdesc.sched = ic_get_default_sched();

    let rate = (*tx_rate_config).rate;
    if rate != 0 {
        txdesc.rate = rate as u8;
    } else if band != wifi_band_t_WIFI_BAND_5G {
        txdesc.rate = 0;
    } else {
        txdesc.rate = wifi_phy_rate_t_WIFI_PHY_RATE_6M as u8;
    }

    let phymode = (*tx_rate_config).phymode;
    if phymode == wifi_phy_mode_t_WIFI_PHY_MODE_HE20 {
        txdesc.flags |= 0x8000_0000;
        let mut v = txdesc.field_2c.field_2c_32;
        v = ((((*tx_rate_config).ersu as u32 + 6) & 0x0f) << 3) | (v & 0x87);
        txdesc.field_2c.field_2c_32 = v;
        if (*tx_rate_config).dcm {
            txdesc.field_30.bytes.field_31 |= 0x80;
        }
    } else if phymode == wifi_phy_mode_t_WIFI_PHY_MODE_VHT20 {
        txdesc.flags |= 0x0100_0000;
    }

    let bw_is_bw40 = if bw == wifi_bandwidth_t_WIFI_BW40 { 1u32 } else { 0u32 };
    txdesc.field_8 = (bw_is_bw40 << 0x0f) | (txdesc.field_8 & 0xffff_7fff);

    if en_sys_seq {
        txdesc.flags |= 1;
    }

    txdesc.field_10 = (txdesc.field_10 & 0xfff3_ffff) | (((ifx as u32) & wifi_interface_t_WIFI_IF_MAX) << 0x12);
    txdesc.field_14 = 0x100;

    ieee80211_post_hmac_tx(eb as *mut _ as *mut c_void);

    if let Some(f) = unlock {
        f(g_wifi_global_lock);
    }

    ESP_OK as i32
}
