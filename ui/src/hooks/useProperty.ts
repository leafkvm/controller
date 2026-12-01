// Property cache + event bus: the frontend side of proto.proto's
// "the client is a reducer over property_update".
//
// THE MODEL
//
//   * The server pushes EVERY non-lazy property once on connect, then
//     pushes each one again whenever it changes — including changes this
//     client asked for. There is nothing to poll and nothing to re-read
//     after a write.
//   * EXCEPT what the session's tier may not read ([(leafkvm.tier)] on the
//     arm): it is never sent and stays `undefined` forever. Gate UI that
//     needs such a property with `useCanReadProperty`.
//   * Exactly five properties are [lazy] and never arrive unasked:
//     systemMetrics, systemTime, virtualMediaStats, tailscaleStatus,
//     rustdeskStatus. Read them with `requestProperty()` (or use
//     `useLazyProperty`); the answer lands in the same cache as a push.
//   * `set_property` REPLACES THE WHOLE MESSAGE. `setProperty()` below
//     therefore does a read-modify-write against the cached value; never
//     hand-build a Property arm with only the field you meant to change.
//   * Writes answer ok/Error only — the new value comes back as a push.
//     Do not read anything out of a `setProperty` result. A failed write
//     is reported globally like any request (see `RequestOptions`).
//
// TYPICAL USE (this is the pattern to copy):
//
//   const usb = useProperty("usbConfig");                  // read
//   await setProperty("usbConfig", { massStorage: true }); // write (merged)
//   await setProperty("jiggler", cur => ({ ...cur, enabled: !cur.enabled }));
//   const metrics = useLazyProperty("systemMetrics", 2000); // lazy + poll
//   useKvmEvent("wpaEvent", event => { ... });              // events

import { create as createMessage, getOption } from "@bufbuild/protobuf";
import { useEffect, useEffectEvent } from "react";
import { create } from "zustand";

import { Tier, tier as tierOption } from "@/api/gen/options_pb";
import {
  PropertySchema,
  type Event as KvmEvent,
  type Property,
  Response,
} from "@/api/gen/proto_pb";

import {
  request,
  requestValue,
  rpcFailure,
  settle,
  tierAllows,
  useKvmConnection,
  type AccessTier,
  type RequestOptions,
  type RpcOutcome,
} from "./useKvmClient";

type PropertyArm = Extract<Property["prop"], { case: string }>;

/** Every property's identity: the camelCase name of its `Property.prop`
 * oneof arm, e.g. "networkConfig", "keysDownState", "edidConfig". */
export type PropertyCase = PropertyArm["case"];

/** The decoded message type behind one property case. */
export type PropertyValue<C extends PropertyCase> = Extract<PropertyArm, { case: C }>["value"];

type PropertyMap = { [C in PropertyCase]?: PropertyValue<C> };

const PROPERTY_ARMS = PropertySchema.oneofs.find(oneof => oneof.localName === "prop")!.fields;

/** Property oneof field numbers, read off the descriptor so the table can
 * never drift from proto.proto. `request_property` takes a name or a
 * number; the number spares the server a lookup. */
const PROPERTY_NUMBERS = new Map<string, number>(
  PROPERTY_ARMS.map(field => [field.localName, field.number]),
);

const ACCESS_TIERS: Record<Tier, AccessTier> = {
  [Tier.READ_ONLY]: "read_only",
  [Tier.CONTROL]: "control",
  [Tier.FULL]: "full",
};

/** Minimum tier that receives each property: its [(leafkvm.tier)] option. */
const PROPERTY_TIERS = new Map<string, AccessTier>(
  PROPERTY_ARMS.map(field => [field.localName, ACCESS_TIERS[getOption(field, tierOption)]]),
);

/** Whether a session of `tier` receives this property at all. */
function tierCanReadProperty(tier: string | null, propertyCase: PropertyCase): boolean {
  return tierAllows(tier, PROPERTY_TIERS.get(propertyCase) ?? "full");
}

/** Whether the current session receives this property. When it does not,
 * `useProperty` stays `undefined` for good: hide what depends on it
 * instead of showing it as loading. */
export function useCanReadProperty(propertyCase: PropertyCase): boolean {
  return useKvmConnection(state => tierCanReadProperty(state.tier, propertyCase));
}

interface PropertyState {
  /** Last value seen for every property that has ever been pushed. */
  props: PropertyMap;
  /** Feed one `property_update` in. Called by KvmClientProvider. */
  apply: (property: Property) => void;
  /** Drop everything (a new session re-sends the whole burst). */
  clear: () => void;
}

export const usePropertyStore = create<PropertyState>(set => ({
  props: {},
  apply: property => {
    const arm = property.prop;
    if (arm.case === undefined) return;
    set(state => ({ props: { ...state.props, [arm.case]: arm.value } as PropertyMap }));
  },
  clear: () => set({ props: {} }),
}));

/**
 * Subscribe to one property. `undefined` until the server has pushed it
 * (so: until the on-connect burst lands, or — for a lazy property —
 * until something has requested it).
 */
export function useProperty<C extends PropertyCase>(propertyCase: C): PropertyValue<C> | undefined {
  return usePropertyStore(state => state.props[propertyCase]);
}

/** Same, outside React (zustand actions, event handlers, helpers). */
export function getProperty<C extends PropertyCase>(propertyCase: C): PropertyValue<C> | undefined {
  return usePropertyStore.getState().props[propertyCase];
}

/**
 * Read one property's current value into the cache. The ONLY way to get
 * the five [lazy] ones; any other property is already cached and kept
 * current by pushes. Only this client gets the answer. Background work,
 * so a failure is not reported.
 */
export async function requestProperty(propertyCase: PropertyCase): Promise<RpcOutcome<Property>> {
  const outcome = await requestValue(
    {
      case: "requestProperty",
      value: { property: { case: "number", value: PROPERTY_NUMBERS.get(propertyCase)! } },
    },
    "requestProperty",
    { quiet: true },
  );
  if (outcome.ok) usePropertyStore.getState().apply(outcome.value);
  return outcome;
}

/**
 * Write a property, read-modify-write.
 *
 * CRITICAL: `set_property` replaces the whole message, so a partial
 * update has to be merged onto the last value the server pushed. Pass
 * either a patch object (shallow-merged) or a function of the current
 * value. Fails cleanly if the property has not been cached yet — merging
 * against nothing would silently clear every other field.
 *
 *   await setProperty("edidConfig", { mode: VideoInputMode.VGA }); // keeps hdmi/vga paths
 *   await setProperty("wlanConfig", cur => ({ ...cur, ap: { ...cur.ap, psk } }));
 *
 * The result carries no value: react to the `property_update` push (i.e.
 * just re-render off `useProperty`) instead.
 */
export function setProperty<C extends PropertyCase>(
  propertyCase: C,
  update: Partial<PropertyValue<C>> | ((current: PropertyValue<C>) => PropertyValue<C>),
  options?: RequestOptions,
): Promise<RpcOutcome<Response>> {
  const current = getProperty(propertyCase);
  if (current === undefined) {
    return Promise.resolve(
      settle(rpcFailure(`cannot write ${propertyCase}: no value received yet`), options),
    );
  }
  const next = (typeof update === "function"
    ? update(current)
    : { ...current, ...update }) as unknown as PropertyValue<C>;
  return request(
    {
      case: "setProperty",
      value: createMessage(PropertySchema, {
        prop: { case: propertyCase, value: next } as PropertyArm,
      }),
    },
    options,
  );
}

/**
 * A [lazy] property: requested once per session and, with `intervalMs`,
 * re-requested on that cadence while the component is mounted. This is
 * the only place a poll is still correct — everything else is pushed.
 */
export function useLazyProperty<C extends PropertyCase>(
  propertyCase: C,
  intervalMs?: number,
): PropertyValue<C> | undefined {
  const generation = useKvmConnection(state => state.generation);
  const readable = useCanReadProperty(propertyCase);
  const value = useProperty(propertyCase);

  useEffect(() => {
    if (generation === 0 || !readable) return;
    void requestProperty(propertyCase);
    if (!intervalMs) return;
    const timer = setInterval(() => void requestProperty(propertyCase), intervalMs);
    return () => clearInterval(timer);
  }, [propertyCase, intervalMs, generation, readable]);

  return value;
}

// ---------------------------------------------------------------------------
// Events
// ---------------------------------------------------------------------------

type EventArm = Extract<KvmEvent["event"], { case: string }>;
export type EventCase = EventArm["case"];
export type EventValue<C extends EventCase> = Extract<EventArm, { case: C }>["value"];

type EventListener = (value: never) => void;
const listeners = new Map<EventCase, Set<EventListener>>();

/** Fan one `Event` out to its subscribers. Called by KvmClientProvider. */
export function dispatchKvmEvent(event: KvmEvent): void {
  const arm = event.event;
  if (arm.case === undefined) return;
  const set = listeners.get(arm.case);
  if (!set) return;
  for (const listener of [...set]) {
    (listener as (value: unknown) => void)(arm.value);
  }
}

/**
 * Subscribe to one server event for the lifetime of the component. The
 * handler is kept in a ref, so it does not need to be memoized and its
 * closure is always current. A null `eventCase` subscribes to nothing.
 */
export function useKvmEvent<C extends EventCase>(
  eventCase: C | null,
  handler: (value: EventValue<C>) => void,
): void {
  const onEvent = useEffectEvent(handler);

  useEffect(() => {
    if (eventCase === null) return;
    const listener = ((value: EventValue<C>) => onEvent(value)) as EventListener;
    let set = listeners.get(eventCase);
    if (!set) {
      set = new Set();
      listeners.set(eventCase, set);
    }
    set.add(listener);
    return () => {
      set.delete(listener);
    };
  }, [eventCase]);
}
