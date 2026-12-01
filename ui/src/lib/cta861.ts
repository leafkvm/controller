import type { Timing } from "./edid";

/** A CTA-861 mode timing without the caller-supplied image size/border. */
export type CtaTiming = Omit<Timing, "h_image_size_mm" | "v_image_size_mm" | "h_border" | "v_border">;

export interface CtaMode {
  vic: number;
  comment: string;
  fps: number;
  timing: CtaTiming;
}

export const CTA861_MODES: CtaMode[] = [
  { vic: 16, comment: "1920x1080@60Hz", fps: 60, timing: { pixel_clock_khz: 148500, h_active: 1920, h_blank: 280, h_front_porch: 88, h_sync: 44, v_active: 1080, v_blank: 45, v_front_porch: 4, v_sync: 5, h_sync_positive: true, v_sync_positive: true } },
  { vic: 31, comment: "1920x1080@50Hz", fps: 50, timing: { pixel_clock_khz: 148500, h_active: 1920, h_blank: 720, h_front_porch: 528, h_sync: 44, v_active: 1080, v_blank: 45, v_front_porch: 4, v_sync: 5, h_sync_positive: true, v_sync_positive: true } },
  { vic: 111, comment: "1920x1080@48Hz", fps: 48, timing: { pixel_clock_khz: 148500, h_active: 1920, h_blank: 830, h_front_porch: 638, h_sync: 44, v_active: 1080, v_blank: 45, v_front_porch: 4, v_sync: 5, h_sync_positive: true, v_sync_positive: true } },
  { vic: 34, comment: "1920x1080@30Hz", fps: 30, timing: { pixel_clock_khz: 74250, h_active: 1920, h_blank: 280, h_front_porch: 88, h_sync: 44, v_active: 1080, v_blank: 45, v_front_porch: 4, v_sync: 5, h_sync_positive: true, v_sync_positive: true } },
  { vic: 33, comment: "1920x1080@25Hz", fps: 25, timing: { pixel_clock_khz: 74250, h_active: 1920, h_blank: 720, h_front_porch: 528, h_sync: 44, v_active: 1080, v_blank: 45, v_front_porch: 4, v_sync: 5, h_sync_positive: true, v_sync_positive: true } },
  { vic: 32, comment: "1920x1080@24Hz", fps: 24, timing: { pixel_clock_khz: 74250, h_active: 1920, h_blank: 830, h_front_porch: 638, h_sync: 44, v_active: 1080, v_blank: 45, v_front_porch: 4, v_sync: 5, h_sync_positive: true, v_sync_positive: true } },
  { vic: 83, comment: "1680x720@60Hz", fps: 60, timing: { pixel_clock_khz: 99000, h_active: 1680, h_blank: 520, h_front_porch: 260, h_sync: 40, v_active: 720, v_blank: 30, v_front_porch: 5, v_sync: 5, h_sync_positive: true, v_sync_positive: true } },
  { vic: 82, comment: "1680x720@50Hz", fps: 50, timing: { pixel_clock_khz: 82500, h_active: 1680, h_blank: 520, h_front_porch: 260, h_sync: 40, v_active: 720, v_blank: 30, v_front_porch: 5, v_sync: 5, h_sync_positive: true, v_sync_positive: true } },
  { vic: 110, comment: "1680x720@48Hz", fps: 48, timing: { pixel_clock_khz: 99000, h_active: 1680, h_blank: 1070, h_front_porch: 810, h_sync: 40, v_active: 720, v_blank: 30, v_front_porch: 5, v_sync: 5, h_sync_positive: true, v_sync_positive: true } },
  { vic: 81, comment: "1680x720@30Hz", fps: 30, timing: { pixel_clock_khz: 59400, h_active: 1680, h_blank: 960, h_front_porch: 700, h_sync: 40, v_active: 720, v_blank: 30, v_front_porch: 5, v_sync: 5, h_sync_positive: true, v_sync_positive: true } },
  { vic: 80, comment: "1680x720@25Hz", fps: 25, timing: { pixel_clock_khz: 59400, h_active: 1680, h_blank: 1488, h_front_porch: 1228, h_sync: 40, v_active: 720, v_blank: 30, v_front_porch: 5, v_sync: 5, h_sync_positive: true, v_sync_positive: true } },
  { vic: 79, comment: "1680x720@24Hz", fps: 24, timing: { pixel_clock_khz: 59400, h_active: 1680, h_blank: 1620, h_front_porch: 1360, h_sync: 40, v_active: 720, v_blank: 30, v_front_porch: 5, v_sync: 5, h_sync_positive: true, v_sync_positive: true } },
  { vic: 29, comment: "1440x576@50Hz", fps: 50, timing: { pixel_clock_khz: 54000, h_active: 1440, h_blank: 288, h_front_porch: 24, h_sync: 128, v_active: 576, v_blank: 49, v_front_porch: 5, v_sync: 5, h_sync_positive: false, v_sync_positive: false } },
  { vic: 14, comment: "1440x480@60Hz", fps: 60, timing: { pixel_clock_khz: 54000, h_active: 1440, h_blank: 276, h_front_porch: 32, h_sync: 124, v_active: 480, v_blank: 45, v_front_porch: 9, v_sync: 6, h_sync_positive: false, v_sync_positive: false } },
  { vic: 47, comment: "1280x720@120Hz", fps: 120, timing: { pixel_clock_khz: 148500, h_active: 1280, h_blank: 370, h_front_porch: 110, h_sync: 40, v_active: 720, v_blank: 30, v_front_porch: 5, v_sync: 5, h_sync_positive: true, v_sync_positive: true } },
  { vic: 41, comment: "1280x720@100Hz", fps: 100, timing: { pixel_clock_khz: 148500, h_active: 1280, h_blank: 700, h_front_porch: 440, h_sync: 40, v_active: 720, v_blank: 30, v_front_porch: 5, v_sync: 5, h_sync_positive: true, v_sync_positive: true } },
  { vic: 4, comment: "1280x720@60Hz", fps: 60, timing: { pixel_clock_khz: 74250, h_active: 1280, h_blank: 370, h_front_porch: 110, h_sync: 40, v_active: 720, v_blank: 30, v_front_porch: 5, v_sync: 5, h_sync_positive: true, v_sync_positive: true } },
  { vic: 19, comment: "1280x720@50Hz", fps: 50, timing: { pixel_clock_khz: 74250, h_active: 1280, h_blank: 700, h_front_porch: 440, h_sync: 40, v_active: 720, v_blank: 30, v_front_porch: 5, v_sync: 5, h_sync_positive: true, v_sync_positive: true } },
  { vic: 108, comment: "1280x720@48Hz", fps: 48, timing: { pixel_clock_khz: 90000, h_active: 1280, h_blank: 1220, h_front_porch: 960, h_sync: 40, v_active: 720, v_blank: 30, v_front_porch: 5, v_sync: 5, h_sync_positive: true, v_sync_positive: true } },
  { vic: 62, comment: "1280x720@30Hz", fps: 30, timing: { pixel_clock_khz: 74250, h_active: 1280, h_blank: 2020, h_front_porch: 1760, h_sync: 40, v_active: 720, v_blank: 30, v_front_porch: 5, v_sync: 5, h_sync_positive: true, v_sync_positive: true } },
  { vic: 61, comment: "1280x720@25Hz", fps: 25, timing: { pixel_clock_khz: 74250, h_active: 1280, h_blank: 2680, h_front_porch: 2420, h_sync: 40, v_active: 720, v_blank: 30, v_front_porch: 5, v_sync: 5, h_sync_positive: true, v_sync_positive: true } },
  { vic: 60, comment: "1280x720@24Hz", fps: 24, timing: { pixel_clock_khz: 59400, h_active: 1280, h_blank: 2020, h_front_porch: 1760, h_sync: 40, v_active: 720, v_blank: 30, v_front_porch: 5, v_sync: 5, h_sync_positive: true, v_sync_positive: true } },
  { vic: 52, comment: "720x576@200Hz", fps: 200, timing: { pixel_clock_khz: 108000, h_active: 720, h_blank: 144, h_front_porch: 12, h_sync: 64, v_active: 576, v_blank: 49, v_front_porch: 5, v_sync: 5, h_sync_positive: false, v_sync_positive: false } },
  { vic: 42, comment: "720x576@100Hz", fps: 100, timing: { pixel_clock_khz: 54000, h_active: 720, h_blank: 144, h_front_porch: 12, h_sync: 64, v_active: 576, v_blank: 49, v_front_porch: 5, v_sync: 5, h_sync_positive: false, v_sync_positive: false } },
  { vic: 17, comment: "720x576@50Hz", fps: 50, timing: { pixel_clock_khz: 27000, h_active: 720, h_blank: 144, h_front_porch: 12, h_sync: 64, v_active: 576, v_blank: 49, v_front_porch: 5, v_sync: 5, h_sync_positive: false, v_sync_positive: false } },
  { vic: 56, comment: "720x480@240Hz", fps: 240, timing: { pixel_clock_khz: 108000, h_active: 720, h_blank: 138, h_front_porch: 16, h_sync: 62, v_active: 480, v_blank: 45, v_front_porch: 9, v_sync: 6, h_sync_positive: false, v_sync_positive: false } },
  { vic: 48, comment: "720x480@120Hz", fps: 120, timing: { pixel_clock_khz: 54000, h_active: 720, h_blank: 138, h_front_porch: 16, h_sync: 62, v_active: 480, v_blank: 45, v_front_porch: 9, v_sync: 6, h_sync_positive: false, v_sync_positive: false } },
  { vic: 2, comment: "720x480@60Hz", fps: 60, timing: { pixel_clock_khz: 27000, h_active: 720, h_blank: 138, h_front_porch: 16, h_sync: 62, v_active: 480, v_blank: 45, v_front_porch: 9, v_sync: 6, h_sync_positive: false, v_sync_positive: false } },
  { vic: 1, comment: "640x480@60Hz", fps: 60, timing: { pixel_clock_khz: 25175, h_active: 640, h_blank: 160, h_front_porch: 16, h_sync: 96, v_active: 480, v_blank: 45, v_front_porch: 10, v_sync: 2, h_sync_positive: false, v_sync_positive: false } },
];
