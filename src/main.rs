#![no_std]
#![no_main]
#![allow(static_mut_refs)]

#[macro_use]
extern crate log;
#[macro_use]
extern crate alloc;
#[macro_use]
extern crate esp_metadata_generated;

const KNOTS_TO_MS: f32 = 0.5144;

mod init;
mod ecc;
mod storage;
mod util;
mod wifi;

use alloc::borrow::ToOwned;
use alloc::string::String;
use core::mem::{take, MaybeUninit};
use esp_alloc as _;

pub static IO_LOCK: embassy_sync::semaphore::FairSemaphore<
    embassy_sync::blocking_mutex::raw::CriticalSectionRawMutex,
    2,
> = embassy_sync::semaphore::FairSemaphore::new(1);

pub static RAND: embassy_sync::mutex::Mutex<
    embassy_sync::blocking_mutex::raw::CriticalSectionRawMutex,
    MaybeUninit<rand_chacha::ChaCha12Rng>,
> = embassy_sync::mutex::Mutex::new(MaybeUninit::uninit());

pub static SHA: embassy_sync::mutex::Mutex<
    embassy_sync::blocking_mutex::raw::CriticalSectionRawMutex,
    MaybeUninit<esp_hal::sha::Sha>,
> = embassy_sync::mutex::Mutex::new(MaybeUninit::uninit());

pub static AES: embassy_sync::mutex::Mutex<
    embassy_sync::blocking_mutex::raw::CriticalSectionRawMutex,
    MaybeUninit<esp_hal::aes::Aes>,
> = embassy_sync::mutex::Mutex::new(MaybeUninit::uninit());

pub static SERIAL_TX: embassy_sync::channel::Channel<
    embassy_sync::blocking_mutex::raw::CriticalSectionRawMutex,
    alloc::borrow::Cow<'static, [u8]>,
    100
> = embassy_sync::channel::Channel::new();

pub static WIFI_TX: embassy_sync::channel::Channel<
    embassy_sync::blocking_mutex::raw::CriticalSectionRawMutex,
    alloc::borrow::Cow<'static, [u8]>,
    10
> = embassy_sync::channel::Channel::new();

pub static GPS_LOG: embassy_sync::mutex::Mutex<
    embassy_sync::blocking_mutex::raw::CriticalSectionRawMutex,
    array_deque::StackArrayDeque<GpsFix, 20>
> = embassy_sync::mutex::Mutex::new(array_deque::StackArrayDeque::new());

pub struct Fs(
    embassy_sync::mutex::Mutex<
        embassy_sync::blocking_mutex::raw::CriticalSectionRawMutex,
        MaybeUninit<
            littlefs2::fs::Filesystem<
                'static,
                storage::LfsFlash<
                    esp_bootloader_esp_idf::partitions::FlashRegion<
                        'static,
                        esp_storage::FlashStorage<'static>,
                    >,
                >,
            >,
        >,
    >,
);
unsafe impl Sync for Fs {}
unsafe impl Send for Fs {}

pub static FS: Fs = Fs(embassy_sync::mutex::Mutex::new(MaybeUninit::uninit()));

#[derive(Debug, Clone, Copy)]
struct GpsFix {
    latitude: f64,
    longitude: f64,
    altitude: Option<f32>,
    horizontal_dop: Option<f32>,
    vertical_dop: Option<f32>,
    speed_knots: Option<f32>,
    course_degrees: Option<f32>,
    time: chrono::DateTime<chrono::Utc>,
}

#[derive(Default)]
struct GpsFixBuilder {
    rmc: Option<nmea::sentences::rmc::RmcData>,
    gsa: Option<nmea::sentences::gsa::GsaData>,
    gga: Option<nmea::sentences::gga::GgaData>,
}

impl GpsFixBuilder {
    fn add_sentence(&mut self, sentence: nmea::ParseResult) {
        match sentence {
            nmea::ParseResult::RMC(rmc) => {
                self.rmc = Some(rmc);
            },
            nmea::ParseResult::GSA(gsa) => {
                self.gsa = Some(gsa);
            },
            nmea::ParseResult::GGA(gga) => {
                self.gga = Some(gga);
            },
            _ => {}
        }
    }

    fn try_build_fix(&self) -> Option<GpsFix> {
        let rmc = self.rmc.as_ref()?;
        let gsa = self.gsa.as_ref()?;
        let gga = self.gga.as_ref()?;
        if rmc.status_of_fix == nmea::sentences::rmc::RmcStatusOfFix::Invalid {
            return None;
        }
        Some(GpsFix {
            latitude: rmc.lat?,
            longitude: rmc.lon?,
            altitude: gga.altitude,
            horizontal_dop: gsa.hdop,
            vertical_dop: gsa.vdop,
            speed_knots: rmc.speed_over_ground,
            course_degrees: rmc.true_course,
            time: rmc.fix_date?.and_time(rmc.fix_time?).and_utc(),
        })
    }
}

#[embassy_executor::task]
async fn gps(uart: esp_hal::peripherals::UART1<'static>, tx: esp_hal::peripherals::GPIO3<'static>, rx: esp_hal::peripherals::GPIO2<'static>) {
    let mut uart = esp_hal::uart::Uart::new(uart, esp_hal::uart::Config::default()
        .with_baudrate(9600)
        .with_data_bits(esp_hal::uart::DataBits::_8)
        .with_stop_bits(esp_hal::uart::StopBits::_1)
        .with_parity(esp_hal::uart::Parity::None)
    ).unwrap()
        .with_rx(rx)
        .with_tx(tx)
        .into_async();

    let mut rx_buf = [0u8; 128];
    let mut line = alloc::vec::Vec::new();
    let mut fix_builder = GpsFixBuilder::default();

    loop {
        let n = match uart.read_async(&mut rx_buf).await {
            Ok(n) => n,
            Err(e) => {
                log::error!("Failed to read UART: {:?}", e);
                continue;
            }
        };
        for &b in &rx_buf[..n] {
            match b {
                b'\n' => {
                    let nmea_line = match nmea::parse_bytes(&line) {
                        Ok(nmea_line) => nmea_line,
                        Err(err) => {
                            log::warn!("Failed to parse NMEA line: {:?}", err);
                            line.clear();
                            continue
                        }
                    };
                    fix_builder.add_sentence(nmea_line);
                    if let Some(fix) = fix_builder.try_build_fix() {
                        fix_builder = GpsFixBuilder::default();
                        log::info!("GPS: {:?}", fix);
                        GPS_LOG.lock().await.push_front(fix);
                    }
                    line.clear();
                }
                b'\r' => {}
                _ => line.push(b),
            }
        }
    }
}

#[embassy_executor::task]
async fn main(mac_address: c_its::ieee80211::mac_parser::MACAddress) {
    let mut seq: u32 = 1;
    loop {
        let Some(latest_gps_fix) = ({
            GPS_LOG.lock().await.front().map(|f| *f)
        }) else {
            embassy_time::Timer::after_millis(300).await;
            continue;
        };

        let mut low_frequency = None;

        if seq % 4 == 0 {
            let mut path = vec![];
            let mut last_fix = latest_gps_fix;
            for fix in GPS_LOG.lock().await.iter().skip(1) {
                path.push(c_its::asn::etsi_its_cdd::PathPoint {
                    path_position: c_its::asn::etsi_its_cdd::DeltaReferencePosition {
                        delta_latitude: c_its::asn::etsi_its_cdd::DeltaLatitude(((fix.latitude - last_fix.latitude) * 10_000_000.0) as i32),
                        delta_longitude: c_its::asn::etsi_its_cdd::DeltaLongitude(((fix.longitude - last_fix.longitude) * 10_000_000.0) as i32),
                        delta_altitude: c_its::asn::etsi_its_cdd::DeltaAltitude(
                            ((fix.altitude.unwrap_or_default() - last_fix.altitude.unwrap_or_default()) * 100.0) as i16
                        ),
                    },
                    path_delta_time: Some(c_its::asn::etsi_its_cdd::PathDeltaTime(
                        rasn::types::Integer::from(((last_fix.time - fix.time).as_seconds_f64() * 100.0) as u64)
                    )),
                });
                last_fix = *fix;
            }
            low_frequency = Some(c_its::asn::cam_pdu_descriptions::LowFrequencyContainer::basicVehicleContainerLowFrequency(
                c_its::asn::cam_pdu_descriptions::BasicVehicleContainerLowFrequency {
                    vehicle_role: c_its::asn::etsi_its_cdd::VehicleRole::default,
                    exterior_lights: c_its::asn::etsi_its_cdd::ExteriorLights(
                        rasn::types::FixedBitString::new([0; 8])
                    ),
                    path_history: c_its::asn::etsi_its_cdd::Path(path),
                }
            ))
        }

        let cam = c_its::asn::cam_pdu_descriptions::CAM {
            header: c_its::asn::etsi_its_cdd::ItsPduHeader {
                protocol_version: c_its::asn::etsi_its_cdd::OrdinalNumber1B(2),
                message_id: c_its::asn::etsi_its_cdd::MessageId(2),
                station_id: c_its::asn::etsi_its_cdd::StationId(1),
            },
            cam: c_its::asn::cam_pdu_descriptions::CamPayload {
                generation_delta_time: c_its::asn::etsi_its_cdd::GenerationDeltaTime(0),
                cam_parameters: c_its::asn::cam_pdu_descriptions::CamParameters::new(
                    c_its::asn::etsi_its_cdd::BasicContainer::new(
                        c_its::asn::etsi_its_cdd::TrafficParticipantType(1),
                        c_its::asn::etsi_its_cdd::ReferencePositionWithConfidence {
                            latitude: c_its::asn::etsi_its_cdd::Latitude((latest_gps_fix.latitude * 10_000_000.0) as i32),
                            longitude: c_its::asn::etsi_its_cdd::Longitude((latest_gps_fix.longitude * 10_000_000.0) as i32),
                            position_confidence_ellipse: match latest_gps_fix.horizontal_dop {
                                Some(hdop) => c_its::asn::etsi_its_cdd::PositionConfidenceEllipse {
                                    semi_major_axis_length: c_its::asn::etsi_its_cdd::SemiAxisLength((hdop * 100.0) as u16),
                                    semi_minor_axis_length: c_its::asn::etsi_its_cdd::SemiAxisLength((hdop * 100.0) as u16),
                                    semi_major_axis_orientation: c_its::asn::etsi_its_cdd::Wgs84AngleValue(0)
                                },
                                None => c_its::asn::etsi_its_cdd::PositionConfidenceEllipse {
                                    semi_major_axis_length: c_its::asn::etsi_its_cdd::SemiAxisLength(4094),
                                    semi_minor_axis_length: c_its::asn::etsi_its_cdd::SemiAxisLength(4094),
                                    semi_major_axis_orientation: c_its::asn::etsi_its_cdd::Wgs84AngleValue(0)
                                }
                            },
                            altitude: match latest_gps_fix.altitude {
                                Some(alt) => c_its::asn::etsi_its_cdd::Altitude {
                                    altitude_value: c_its::asn::etsi_its_cdd::AltitudeValue((alt * 100.0) as i32),
                                    altitude_confidence: match latest_gps_fix.vertical_dop {
                                        Some(vdop) => if vdop <= 0.01 {
                                            c_its::asn::etsi_its_cdd::AltitudeConfidence::alt_000_01
                                        } else if vdop <= 0.02 {
                                            c_its::asn::etsi_its_cdd::AltitudeConfidence::alt_000_02
                                        } else if vdop <= 0.05 {
                                            c_its::asn::etsi_its_cdd::AltitudeConfidence::alt_000_05
                                        } else if vdop <= 0.10 {
                                            c_its::asn::etsi_its_cdd::AltitudeConfidence::alt_000_10
                                        } else if vdop <= 0.20 {
                                            c_its::asn::etsi_its_cdd::AltitudeConfidence::alt_000_20
                                        } else if vdop <= 0.50 {
                                            c_its::asn::etsi_its_cdd::AltitudeConfidence::alt_000_50
                                        } else if vdop <= 1.00 {
                                            c_its::asn::etsi_its_cdd::AltitudeConfidence::alt_001_00
                                        } else if vdop <= 2.00 {
                                            c_its::asn::etsi_its_cdd::AltitudeConfidence::alt_002_00
                                        } else if vdop <= 5.00 {
                                            c_its::asn::etsi_its_cdd::AltitudeConfidence::alt_005_00
                                        } else if vdop <= 10.00 {
                                            c_its::asn::etsi_its_cdd::AltitudeConfidence::alt_010_00
                                        } else if vdop <= 20.00 {
                                            c_its::asn::etsi_its_cdd::AltitudeConfidence::alt_020_00
                                        } else if vdop <= 50.00 {
                                            c_its::asn::etsi_its_cdd::AltitudeConfidence::alt_050_00
                                        } else if vdop <= 100.00 {
                                            c_its::asn::etsi_its_cdd::AltitudeConfidence::alt_100_00
                                        } else if vdop <= 200.00 {
                                            c_its::asn::etsi_its_cdd::AltitudeConfidence::alt_200_00
                                        } else {
                                            c_its::asn::etsi_its_cdd::AltitudeConfidence::outOfRange
                                        },
                                        None => c_its::asn::etsi_its_cdd::AltitudeConfidence::unavailable
                                    }
                                },
                                None => c_its::asn::etsi_its_cdd::Altitude {
                                    altitude_value: c_its::asn::etsi_its_cdd::AltitudeValue(800001),
                                    altitude_confidence: c_its::asn::etsi_its_cdd::AltitudeConfidence::unavailable
                                }
                            }
                        }
                    ),
                    c_its::asn::cam_pdu_descriptions::HighFrequencyContainer::basicVehicleContainerHighFrequency(
                        c_its::asn::cam_pdu_descriptions::BasicVehicleContainerHighFrequency {
                            heading: match latest_gps_fix.course_degrees {
                                Some(course_degrees) =>  c_its::asn::etsi_its_cdd::Heading {
                                    heading_value: c_its::asn::etsi_its_cdd::HeadingValue((course_degrees * 10.0) as u16),
                                    heading_confidence: c_its::asn::etsi_its_cdd::HeadingConfidence(127),
                                },
                                None => c_its::asn::etsi_its_cdd::Heading {
                                    heading_value: c_its::asn::etsi_its_cdd::HeadingValue(3601),
                                    heading_confidence: c_its::asn::etsi_its_cdd::HeadingConfidence(127),
                                }
                            },
                            speed: match latest_gps_fix.speed_knots {
                                Some(speed) => c_its::asn::etsi_its_cdd::Speed {
                                    speed_value: c_its::asn::etsi_its_cdd::SpeedValue((speed * KNOTS_TO_MS * 100.0) as u16),
                                    speed_confidence: c_its::asn::etsi_its_cdd::SpeedConfidence(127),
                                },
                                None => c_its::asn::etsi_its_cdd::Speed {
                                    speed_value: c_its::asn::etsi_its_cdd::SpeedValue(16383),
                                    speed_confidence: c_its::asn::etsi_its_cdd::SpeedConfidence(127),
                                }
                            },
                            drive_direction: c_its::asn::etsi_its_cdd::DriveDirection::unavailable,
                            vehicle_length: c_its::asn::etsi_its_cdd::VehicleLength {
                                vehicle_length_value: c_its::asn::etsi_its_cdd::VehicleLengthValue(1023),
                                vehicle_length_confidence_indication: c_its::asn::etsi_its_cdd::VehicleLengthConfidenceIndication::unavailable
                            },
                            vehicle_width: c_its::asn::etsi_its_cdd::VehicleWidth(62),
                            longitudinal_acceleration: c_its::asn::etsi_its_cdd::AccelerationComponent {
                                value: c_its::asn::etsi_its_cdd::AccelerationValue(161),
                                confidence: c_its::asn::etsi_its_cdd::AccelerationConfidence(102),
                            },
                            curvature: c_its::asn::etsi_its_cdd::Curvature {
                                curvature_value: c_its::asn::etsi_its_cdd::CurvatureValue(1023),
                                curvature_confidence: c_its::asn::etsi_its_cdd::CurvatureConfidence::unavailable
                            },
                            curvature_calculation_mode: c_its::asn::etsi_its_cdd::CurvatureCalculationMode::unavailable,
                            yaw_rate: c_its::asn::etsi_its_cdd::YawRate {
                                yaw_rate_value: c_its::asn::etsi_its_cdd::YawRateValue(32767),
                                yaw_rate_confidence: c_its::asn::etsi_its_cdd::YawRateConfidence::unavailable
                            },
                            acceleration_control: None,
                            lane_position: None,
                            steering_wheel_angle: None,
                            lateral_acceleration: None,
                            vertical_acceleration: None,
                            performance_class: None,
                            cen_dsrc_tolling_zone: None,
                        }
                    ),
                    low_frequency,
                    None,
                    None,
                )
            }
        };

        let gn_frame = c_its::geo_networking::GeoNetworkingFrame {
            basic_header: c_its::geo_networking::BasicHeader {
                lifetime: core::time::Duration::from_secs(60),
                remaining_hop_limit: 1
            },
            data: c_its::geo_networking::PacketType::Unsecured(c_its::geo_networking::CommonHeader {
                traffic_class: c_its::geo_networking::TrafficClass {
                    store_carry_forward: false,
                    channel_offload: false,
                    traffic_class_id: 2,
                },
                is_mobile: true,
                maximum_hop_limit: 1,
                data: c_its::geo_networking::PacketData::SingleHopBroadcast(c_its::geo_networking::SingleHopBroadcastPacket {
                    source_position: c_its::geo_networking::LongPositionVector {
                        address: c_its::geo_networking::GnAddress {
                            manually_configured: false,
                            traffic_participant_type: 1, // Pedestrian
                            mac_address,
                        },
                        position: c_its::geo_networking::LatLong {
                            latitude: latest_gps_fix.latitude,
                            longitude: latest_gps_fix.longitude,
                        },
                        acquisition_time: c_its::geo_networking::Time::from_datetime(&latest_gps_fix.time),
                        accurate_position: latest_gps_fix.horizontal_dop.map(|v| v < 40.0).unwrap_or(false),
                        speed_ms: latest_gps_fix.speed_knots.unwrap_or(0.0) * KNOTS_TO_MS,
                        heading_deg: latest_gps_fix.course_degrees.unwrap_or(0.0),
                    },
                    media_dependent: [0, 0, 0, 0],
                    inner_data: c_its::geo_networking::InnerData::BtpB {
                        destination_port: 2001,
                        destination_port_info: 0,
                        data: alloc::borrow::Cow::Owned(rasn::uper::encode(&cam).unwrap()),
                    }
                })
            })
        };

        let pkt = c_its::llc::LinkLayerControlPdu {
            dsap_address: 0xAA,
            ssap_address: 0xAA,
            control: c_its::llc::ControlField::Unnumbered {
                modifier: 0,
                poll_final: c_its::llc::PollFinal::Command,
            },
            data: alloc::borrow::Cow::Owned(c_its::llc::SnapPdu {
                protocol: c_its::llc::SnapProtocol::EtherType(c_its::GEO_NETWORKING_ETHERTYPE),
                data: alloc::borrow::Cow::Owned(gn_frame.to_vec()),
            }.to_vec()),
        };

        WIFI_TX.send(pkt.to_vec().into()).await;
        seq += 1;
        embassy_time::Timer::after_millis(300).await;
    }
}