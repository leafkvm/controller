import { create, fromBinary, toBinary, type MessageInitShape } from "@bufbuild/protobuf";
import { create as createStore } from "zustand";

import { HidClientMessageSchema, HidServerMessageSchema } from "./gen/hid_pb";
import type { MessageChannel } from "./transport";

export interface WebHidReportItem {
  isAbsolute?: boolean;
  isArray?: boolean;
  isBufferedBytes?: boolean;
  isConstant?: boolean;
  isLinear?: boolean;
  isRange?: boolean;
  isVolatile?: boolean;
  hasNull?: boolean;
  hasPreferredState?: boolean;
  wrap?: boolean;
  usages?: number[];
  usageMinimum?: number;
  usageMaximum?: number;
  reportSize?: number;
  reportCount?: number;
  unitExponent?: number;
  unitSystem?: string;
  unitFactorLengthExponent?: number;
  logicalMinimum?: number;
  logicalMaximum?: number;
  physicalMinimum?: number;
  physicalMaximum?: number;
}

export interface WebHidReportInfo {
  reportId: number;
  items?: WebHidReportItem[];
}

export interface WebHidCollectionInfo {
  usagePage: number;
  usage: number;
  type?: number;
  children?: WebHidCollectionInfo[];
  inputReports?: WebHidReportInfo[];
  outputReports?: WebHidReportInfo[];
  featureReports?: WebHidReportInfo[];
}

export interface WebHidInputReportEvent extends Event {
  readonly device: WebHidDevice;
  readonly reportId: number;
  readonly data: DataView;
}

export interface WebHidDevice extends EventTarget {
  readonly opened: boolean;
  readonly vendorId: number;
  readonly productId: number;
  readonly productName: string;
  readonly collections: readonly WebHidCollectionInfo[];
  open(): Promise<void>;
  close(): Promise<void>;
  sendReport(reportId: number, data: BufferSource): Promise<void>;
  sendFeatureReport(reportId: number, data: BufferSource): Promise<void>;
  receiveFeatureReport(reportId: number): Promise<DataView>;
}

export interface WebHidConnectionEvent extends Event {
  readonly device: WebHidDevice;
}

export interface WebHidNavigator {
  getDevices(): Promise<WebHidDevice[]>;
  requestDevice(options: {
    filters?: {
      vendorId?: number;
      productId?: number;
      usagePage?: number;
      usage?: number;
    }[];
  }): Promise<WebHidDevice[]>;
  addEventListener(
    type: "connect" | "disconnect",
    listener: (ev: WebHidConnectionEvent) => void,
  ): void;
  removeEventListener(
    type: "connect" | "disconnect",
    listener: (ev: WebHidConnectionEvent) => void,
  ): void;
}

export function getWebHid(): WebHidNavigator | null {
  if (typeof navigator !== "undefined" && "hid" in navigator) {
    return (navigator as unknown as { hid: WebHidNavigator }).hid;
  }
  return null;
}

function pushUnsigned(out: number[], tag: number, val: number) {
  const v = val >>> 0;
  if (v <= 0xff) {
    out.push(tag | 1, v);
  } else if (v <= 0xffff) {
    out.push(tag | 2, v & 0xff, (v >>> 8) & 0xff);
  } else {
    out.push(tag | 3, v & 0xff, (v >>> 8) & 0xff, (v >>> 16) & 0xff, (v >>> 24) & 0xff);
  }
}

function pushSigned(out: number[], tag: number, val: number) {
  if (val >= -128 && val <= 127) {
    out.push(tag | 1, val & 0xff);
  } else if (val >= -32768 && val <= 32767) {
    out.push(tag | 2, val & 0xff, (val >> 8) & 0xff);
  } else {
    out.push(tag | 3, val & 0xff, (val >> 8) & 0xff, (val >> 16) & 0xff, (val >> 24) & 0xff);
  }
}

/** Largest report this can ask the gadget for. f_hid copies `report_length`
 * into the endpoint's wMaxPacketSize, and High-Speed USB caps an interrupt
 * packet at 1024 bytes. */
const MAX_REPORT_BYTES = 1024;

/** Identity of a field inside one report, used to drop the copies Chrome
 * reports for the same field at several levels of the collection tree. */
function fieldKey(item: WebHidReportItem): string {
  return [
    item.usages?.join(",") ?? "",
    item.isRange ? (item.usageMinimum ?? 0) : "",
    item.isRange ? (item.usageMaximum ?? 0) : "",
    item.reportSize ?? 0,
    item.reportCount ?? 0,
    item.logicalMinimum ?? 0,
    item.logicalMaximum ?? 0,
    item.physicalMinimum ?? 0,
    item.physicalMaximum ?? 0,
    item.unitExponent ?? 0,
    item.unitSystem ?? "",
    item.isConstant ? 1 : 0,
    item.isArray ? 1 : 0,
    item.isAbsolute === false ? 1 : 0,
    item.isLinear === false ? 1 : 0,
    item.hasNull ? 1 : 0,
    item.hasPreferredState === false ? 1 : 0,
    item.isVolatile ? 1 : 0,
    item.isBufferedBytes ? 1 : 0,
  ].join("|");
}

const USAGE_NAMES: Record<number, string> = {
  0x00010001: "Pointer",
  0x00010005: "Gamepad",
  0x00010030: "X",
  0x00010031: "Y",
  0x00010032: "Z",
  0x00010033: "Rx",
  0x00010034: "Ry",
  0x00010035: "Rz",
  0x00010036: "Slider",
  0x00010037: "Dial",
  0x00010038: "Wheel",
  0x00010039: "Hat",
  0x000200c4: "Accel",
  0x000200c5: "Brake",
  0x000200c8: "Steering",
};

/** Human name for one field, used by the diagnostics that print the synthesized
 * layout next to what the device actually sends. */
function fieldLabel(item: WebHidReportItem): string {
  if (item.isConstant) return "const";
  const first = item.isRange ? (item.usageMinimum ?? 0) : (item.usages?.[0] ?? 0);
  const named = USAGE_NAMES[first];
  if (named) return named;
  const page = (first >>> 16) & 0xffff;
  const usage = first & 0xffff;
  if (page === 0x09) {
    return item.isRange
      ? `Btn${(item.usageMinimum ?? 0) & 0xffff}..${(item.usageMaximum ?? 0) & 0xffff}`
      : `Btn${usage}`;
  }
  if (page === 0x0c) return `Consumer0x${usage.toString(16)}`;
  return `0x${page.toString(16)}:0x${usage.toString(16)}`;
}

/** Synthesize a binary USB HID report descriptor and endpoint parameters at
 * runtime from a WebHID device's parsed `collections`. */
export function buildHidSpec(device: WebHidDevice): {
  reportDesc: Uint8Array;
  reportLength: number;
  noOutEndpoint: boolean;
  outputReportIds: Set<number>;
  featureReportIds: Set<number>;
  /** Descriptor size per report id, report id byte included. */
  bytesPerReport: Map<number, number>;
  /** Field order and bit widths per report id, for diagnostics. */
  reportLayout: Map<number, { label: string; bits: number }[]>;
} {
  const out: number[] = [];
  let maxBytes = 8;
  const bytesPerReport = new Map<number, number>();
  const reportLayout = new Map<number, { label: string; bits: number }[]>();
  let hasOutput = false;
  const outputIds = new Set<number>();
  const featureIds = new Set<number>();
  let currentPhysMin = 0;
  let currentPhysMax = 0;
  let currentUnitExp = 0;
  let currentUnit = 0;

  const emitReports = (
    reports: WebHidReportInfo[] | undefined,
    mainTag: number,
    ownerPage: number,
  ) => {
    if (!reports) return;
    for (const rep of reports) {
      const reportId = rep.reportId ?? 0;
      if (reportId > 0) {
        pushUnsigned(out, 0x84, reportId); // Report ID
      }
      if (mainTag === 0x90) {
        hasOutput = true;
        if (reportId > 0) outputIds.add(reportId);
      }
      if (mainTag === 0xb0 && reportId > 0) featureIds.add(reportId);

      let totalBits = 0;
      // Usage page of the nested collection currently open, if any.
      let nested: number | null = null;
      for (const item of rep.items ?? []) {
        const size = item.reportSize ?? 0;
        const count = item.reportCount ?? 0;
        totalBits += size * count;
        if (size === 0 || count === 0) continue;
        let layout = reportLayout.get(reportId);
        if (!layout) {
          layout = [];
          reportLayout.set(reportId, layout);
        }
        layout.push({ label: fieldLabel(item), bits: size * count });

        const firstUsage = item.isRange ? (item.usageMinimum ?? 0) : (item.usages?.[0] ?? 0);
        const usagePage = (firstUsage >>> 16) & 0xffff;
        // A field from another usage page (consumer, simulation, digitizer,
        // vendor) belongs in its own collection: that is how real gamepad
        // descriptors carry it, and a flat foreign field inside a Gamepad
        // collection is what strict host parsers trip over. Buttons (0x09) are
        // always flat, and constants keep the section they were declared in,
        // so this only inserts Collection/End Collection items: the report bit
        // layout stays exactly as the device sends it.
        const page: number | null =
          !item.isConstant && usagePage !== 0 && usagePage !== ownerPage && usagePage !== 0x09
            ? usagePage
            : nested;
        if (page !== nested) {
          if (nested !== null) out.push(0xc0); // End Collection
          if (page !== null) {
            pushUnsigned(out, 0x04, page); // Usage Page
            pushUnsigned(out, 0x08, firstUsage & 0xffff); // Usage
            out.push(0xa1, 0x02); // Collection (Logical)
          }
          nested = page;
        }
        if (usagePage > 0) {
          pushUnsigned(out, 0x04, usagePage); // Usage Page
        }
        if (!item.isConstant) {
          if (item.isRange) {
            pushUnsigned(out, 0x18, (item.usageMinimum ?? 0) & 0xffff); // Usage Min
            pushUnsigned(out, 0x28, (item.usageMaximum ?? 0) & 0xffff); // Usage Max
          } else if (item.usages && item.usages.length > 0) {
            for (const u of item.usages) {
              pushUnsigned(out, 0x08, u & 0xffff); // Usage
            }
          }
        }
        const logMin = item.logicalMinimum ?? 0;
        let logMax = item.logicalMaximum ?? 0;
        if (logMin >= 0 && logMax < logMin && size > 0 && size < 31) {
          logMax = (1 << size) - 1;
        }
        pushSigned(out, 0x14, logMin); // Logical Minimum
        pushSigned(out, 0x24, logMax); // Logical Maximum (signed 2's complement)

        const physMin = item.physicalMinimum ?? 0;
        const physMax = item.physicalMaximum ?? 0;
        if (physMin !== currentPhysMin || physMax !== currentPhysMax) {
          pushSigned(out, 0x34, physMin);
          pushSigned(out, 0x44, physMax);
          currentPhysMin = physMin;
          currentPhysMax = physMax;
        }
        const unitExp = (item.unitExponent ?? 0) & 0x0f;
        if (unitExp !== currentUnitExp) {
          pushUnsigned(out, 0x54, unitExp);
          currentUnitExp = unitExp;
        }
        const unit =
          item.unitSystem === "english-rotation"
            ? 0x04 | (((item.unitFactorLengthExponent ?? 0) & 0x0f) << 4)
            : 0;
        if (unit !== currentUnit) {
          pushUnsigned(out, 0x64, unit);
          currentUnit = unit;
        }
        pushUnsigned(out, 0x74, size); // Report Size
        pushUnsigned(out, 0x94, count); // Report Count

        let flags = 0;
        if (item.isConstant) flags |= 1 << 0;
        if (!item.isArray) flags |= 1 << 1;
        if (item.isAbsolute === false) flags |= 1 << 2;
        if (item.wrap) flags |= 1 << 3;
        if (item.isLinear === false) flags |= 1 << 4;
        if (item.hasPreferredState === false) flags |= 1 << 5;
        if (item.hasNull) flags |= 1 << 6;
        if (item.isVolatile) flags |= 1 << 7;
        if (item.isBufferedBytes) flags |= 1 << 8;
        pushUnsigned(out, mainTag, flags);
      }
      if (nested !== null) out.push(0xc0); // End Collection
      const bytes = Math.ceil(totalBits / 8) + (reportId > 0 ? 1 : 0);
      const known = bytesPerReport.get(reportId) ?? 0;
      if (bytes > known) bytesPerReport.set(reportId, bytes);
      if (bytes > maxBytes) maxBytes = bytes;
    }
  };

  // Chrome lists a report under every collection on the path that declares it,
  // so walking the tree and appending unconditionally emits the same fields two
  // or three times. The duplicated axes then make the descriptor longer than
  // the reports the device actually sends: the host parses 15-byte reports that
  // arrive as 11 bytes, which leaves every field past the shortfall stale. Keep
  // one copy of each field per report id; a field repeated within a single
  // report is real (padding, mostly), so only copies from another collection
  // are dropped.
  const mergeReports = (
    col: WebHidCollectionInfo,
    key: "inputReports" | "outputReports" | "featureReports",
  ): WebHidReportInfo[] => {
    const byId = new Map<number, WebHidReportItem[]>();
    const origin = new Map<number, Map<string, number>>();
    let source = 0;
    const addFrom = (c: WebHidCollectionInfo) => {
      const from = source++;
      for (const rep of c[key] ?? []) {
        const id = rep.reportId ?? 0;
        let list = byId.get(id);
        if (!list) {
          list = [];
          byId.set(id, list);
        }
        let seen = origin.get(id);
        if (!seen) {
          seen = new Map();
          origin.set(id, seen);
        }
        for (const item of rep.items ?? []) {
          const key = fieldKey(item);
          const first = seen.get(key);
          if (first !== undefined && first !== from) continue;
          seen.set(key, from);
          list.push(item);
        }
      }
    };
    const visitPhysical = (c: WebHidCollectionInfo) => {
      for (const child of c.children ?? []) {
        if ((child.type ?? 0) === 0) {
          addFrom(child);
          visitPhysical(child);
        }
      }
    };
    const visitOther = (c: WebHidCollectionInfo) => {
      for (const child of c.children ?? []) {
        if ((child.type ?? 0) !== 0) {
          addFrom(child);
        }
        visitOther(child);
      }
    };
    // Field order is the report layout, and Chrome keeps no bit offsets, so the
    // only order available is the collection tree. A descriptor writes the
    // application collection's own fields (padding, hat, buttons) before it
    // opens the sub-collections that hold the axes, so the parent goes first.
    // Everything else is declaration order underneath it, and the first copy of
    // a field wins (see the dedupe in `addFrom`).
    addFrom(col);
    visitPhysical(col);
    visitOther(col);
    return Array.from(byId.entries()).map(([reportId, items]) => ({ reportId, items }));
  };

  const emitCollection = (col: WebHidCollectionInfo) => {
    pushUnsigned(out, 0x04, col.usagePage); // Usage Page
    pushUnsigned(out, 0x08, col.usage); // Usage
    out.push(0xa1, col.type ?? 0x01); // Collection
    emitReports(mergeReports(col, "inputReports"), 0x80, col.usagePage);
    emitReports(mergeReports(col, "outputReports"), 0x90, col.usagePage);
    emitReports(mergeReports(col, "featureReports"), 0xb0, col.usagePage);
    out.push(0xc0); // End Collection
  };

  const gamepadCols = device.collections.filter(
    c => c.usagePage === 0x01 && (c.usage === 0x05 || c.usage === 0x04),
  );
  const cols = gamepadCols.length > 0 ? gamepadCols : device.collections;
  for (const col of cols) {
    emitCollection(col);
  }

  return {
    reportDesc: new Uint8Array(out),
    reportLength: Math.min(Math.max(maxBytes, 8), MAX_REPORT_BYTES),
    bytesPerReport,
    reportLayout,
    noOutEndpoint: !hasOutput,
    outputReportIds: outputIds,
    featureReportIds: featureIds,
  };
}

export interface HidRedirectSession {
  readonly device: WebHidDevice;
  close(): void;
}

export async function startHidRedirect(
  device: WebHidDevice,
  transport: MessageChannel,
  onClose?: () => void,
): Promise<HidRedirectSession> {
  if (!device.opened) {
    await device.open();
  }
  const spec = buildHidSpec(device);
  const descHex = Array.from(spec.reportDesc)
    .map(b => b.toString(16).padStart(2, "0"))
    .join("");
  console.info("[WebHID] device opened:", {
    productName: device.productName,
    vendorId: `0x${device.vendorId.toString(16).padStart(4, "0")}`,
    productId: `0x${device.productId.toString(16).padStart(4, "0")}`,
    collections: device.collections,
    reportLength: spec.reportLength,
    noOutEndpoint: spec.noOutEndpoint,
    reportDescBytes: spec.reportDesc.length,
    reportDescHex: descHex,
  });
  let closed = false;
  let loggedIn = 0;
  const sizeChecked = new Set<number>();

  // Diagnostics: the descriptor is rebuilt from the collection tree, so when a
  // field decodes wrong there is no way to tell which declared field sits on
  // which byte except by watching the bytes move. Collect the first frames and
  // print each byte's range next to the field order that was synthesized from
  // it; moving the sticks, triggers, hat and buttons while it collects shows
  // exactly where the layout diverges.
  interface ByteStat {
    min: number;
    max: number;
    changes: number;
    last: number;
    values: Set<number>;
  }
  interface ReportActivity {
    frames: number;
    bytes: ByteStat[];
  }
  const activity = new Map<number, ReportActivity>();
  const ACTIVITY_FRAMES = 240;
  let activityTimer: ReturnType<typeof setTimeout> | undefined = setTimeout(
    () => reportActivity(),
    5000,
  );

  const reportActivity = () => {
    if (activityTimer !== undefined) {
      clearTimeout(activityTimer);
      activityTimer = undefined;
    }
    for (const [reportId, entry] of activity) {
      const fields = spec.reportLayout.get(reportId) ?? [];
      let bit = 0;
      console.info(
        `[WebHID] report ${reportId}: ${entry.frames} frames, ${entry.bytes.length} bytes; synthesized field order:`,
      );
      console.table(
        fields.map((f, i) => {
          const from = bit / 8;
          bit += f.bits;
          const to = bit / 8;
          return {
            field: `${i} ${f.label}`,
            bits: f.bits,
            fromByte: +from.toFixed(2),
            toByte: +to.toFixed(2),
          };
        }),
      );
      console.info(`[WebHID] report ${reportId}: per-byte activity over those frames:`);
      console.table(
        entry.bytes.map((s, i) => ({
          byte: i,
          last: `0x${s.last.toString(16).padStart(2, "0")}`,
          min: s.min,
          max: s.max,
          changes: s.changes,
          values:
            [...s.values].map(v => v.toString(16).padStart(2, "0")).join(" ") +
            (s.values.size > 8 ? " …" : ""),
        })),
      );
    }
    activity.clear();
  };

  const recordActivity = (reportId: number, bytes: Uint8Array) => {
    if (activityTimer === undefined) return;
    let entry = activity.get(reportId);
    if (!entry) {
      entry = { frames: 0, bytes: [] };
      activity.set(reportId, entry);
    }
    entry.frames += 1;
    bytes.forEach((b, i) => {
      const s = entry.bytes[i];
      if (!s) {
        entry.bytes[i] = { min: b, max: b, changes: 0, last: b, values: new Set([b]) };
        return;
      }
      if (b !== s.last) {
        s.changes += 1;
        s.last = b;
      }
      if (b < s.min) s.min = b;
      if (b > s.max) s.max = b;
      if (s.values.size < 9) s.values.add(b);
    });
    if (entry.frames >= ACTIVITY_FRAMES) reportActivity();
  };

  const send = (msg: MessageInitShape<typeof HidClientMessageSchema>) => {
    if (closed || transport.closed) return;
    try {
      transport.send(toBinary(HidClientMessageSchema, create(HidClientMessageSchema, msg)));
    } catch {
      finish();
    }
  };

  const onInputReport = (event: Event) => {
    const e = event as WebHidInputReportEvent;
    const bytes = new Uint8Array(e.data.buffer, e.data.byteOffset, e.data.byteLength);
    // The synthesized descriptor is only as good as the collection tree it was
    // rebuilt from: if it declares more bytes than the device sends, the host
    // keeps parsing a report that never arrives in full and the tail fields
    // stay stale. Compare once per report id so a regression is visible here
    // instead of as "the gamepad does nothing" later.
    const declared = spec.bytesPerReport.get(e.reportId);
    if (!sizeChecked.has(e.reportId) && declared !== undefined) {
      sizeChecked.add(e.reportId);
      const actual = bytes.length + (e.reportId > 0 ? 1 : 0);
      if (declared !== actual) {
        console.warn(
          `[WebHID] report ${e.reportId} length mismatch: descriptor declares ${declared} bytes, device sends ${actual}`,
        );
      }
    }
    if (loggedIn < 5) {
      loggedIn += 1;
      console.info(
        `[WebHID] inputreport id=${e.reportId} len=${bytes.length} hex=${Array.from(bytes)
          .map(b => b.toString(16).padStart(2, "0"))
          .join("")}`,
      );
    }
    recordActivity(e.reportId, bytes);
    useWebHidStore.setState(s => ({ inReports: s.inReports + 1 }));
    send({
      msg: {
        case: "inputReport",
        value: { reportId: e.reportId, data: bytes },
      },
    });
  };

  const finish = () => {
    if (closed) return;
    closed = true;
    device.removeEventListener("inputreport", onInputReport);
    transport.onFrame = transport.onClose = null;
    transport.close();
    onClose?.();
  };

  transport.onClose = () => finish();
  transport.onFrame = frame => {
    try {
      const { msg } = fromBinary(HidServerMessageSchema, frame);
      if (msg.case === "outputReport") {
        const { reportId, data } = msg.value;
        const payload = new Uint8Array(data);
        if (spec.featureReportIds.has(reportId) && !spec.outputReportIds.has(reportId)) {
          void device.sendFeatureReport(reportId, payload).catch(() => undefined);
        } else {
          void device.sendReport(reportId, payload).catch(() => undefined);
        }
      } else if (msg.case === "getFeatureReport") {
        const reportId = msg.value;
        void device
          .receiveFeatureReport(reportId)
          .then(dv => {
            const bytes = new Uint8Array(dv.buffer, dv.byteOffset, dv.byteLength);
            send({
              msg: {
                case: "featureReport",
                value: { reportId, data: bytes },
              },
            });
          })
          .catch(() => undefined);
      }
    } catch {
      // Ignore malformed frame
    }
  };

  send({
    msg: {
      case: "open",
      value: {
        reportDesc: spec.reportDesc,
        reportLength: spec.reportLength,
        noOutEndpoint: spec.noOutEndpoint,
        vendorId: device.vendorId,
        productId: device.productId,
      },
    },
  });

  device.addEventListener("inputreport", onInputReport);

  return {
    device,
    close: finish,
  };
}

interface WebHidStore {
  sessions: HidRedirectSession[];
  inReports: number;
  addSession: (session: HidRedirectSession) => void;
  removeDevice: (device: WebHidDevice) => void;
}

export const useWebHidStore = createStore<WebHidStore>(set => ({
  sessions: [],
  inReports: 0,
  addSession: session =>
    set(state => ({
      inReports: 0,
      sessions: [...state.sessions.filter(s => s.device !== session.device), session],
    })),
  removeDevice: device =>
    set(state => {
      const target = state.sessions.find(s => s.device === device);
      target?.close();
      return {
        inReports: 0,
        sessions: state.sessions.filter(s => s.device !== device),
      };
    }),
}));

if (typeof window !== "undefined") {
  getWebHid()?.addEventListener("disconnect", ev => {
    useWebHidStore.getState().removeDevice(ev.device);
  });
}
