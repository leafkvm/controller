// SPDX-FileCopyrightText: 2026 LeafKVM Developers <i@kvm.rs>
// SPDX-License-Identifier: AGPL-3.0-only

//! Fixed relative-QP preference for the picture half of the Haar carrier.
use color_eyre::eyre;
use rk_kmpp::{abi::MPP_ENC_SET_ROI_CFG, venc::Venc};

// rk_venc_cmd.h MppEncROIRegion / MppEncROICfg. The ioctl copies this
// inline array; it contains no pointers into userspace.
#[repr(C)]
#[derive(Clone, Copy, Default)]
struct Region {
    x: u16,
    y: u16,
    w: u16,
    h: u16,
    intra: u16,
    quality: i16,
    qp_area_idx: u16,
    area_map_en: u8,
    abs_qp_en: u8,
}

#[repr(C)]
struct Config {
    change: u32,
    number: u32,
    regions: [Region; 8],
}

const _: () = assert!(std::mem::size_of::<Region>() == 16);
const _: () = assert!(std::mem::size_of::<Config>() == 136);

pub(crate) fn configure(venc: &Venc, width: u32, height: u32) -> eyre::Result<()> {
    let mut config = Config {
        change: 1,
        number: 1,
        regions: [Region::default(); 8],
    };
    config.regions[0] = Region {
        w: width.try_into()?,
        h: height.try_into()?,
        quality: -3,
        // abs_qp_en = 0: bias the current RC/AQ result, not a fixed QP.
        ..Region::default()
    };
    venc.control_raw(
        MPP_ENC_SET_ROI_CFG,
        (&config as *const Config).cast(),
        std::mem::size_of::<Config>() as u32,
    )?;
    Ok(())
}
