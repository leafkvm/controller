// Developer test UI for leafkvm-server. Deliberately plain: the tidy part
// is src/api/ (the shared transport layer); this file is buttons,
// textareas and a log. Ported from test-ui/src/App.tsx; rendered by
// @routes/test-ui, which supplies the `.testui` styling scope.

import { useEffect, useRef, useState } from "react";
import { fromJson, getOption, toJson, type JsonValue } from "@bufbuild/protobuf";

import {
  connect,
  manualAuth,
  passwordAuth,
  type InputReportInit,
  type InputSender,
  type KvmClient,
  type TransportKind,
} from "@/api/index";
import { read_only } from "@/api/gen/options_pb";
import {
  EventSchema,
  PropertySchema,
  RequestSchema,
  ResponseSchema,
  type Event as ProtoEvent,
  type Property,
  type Response,
} from "@/api/gen/proto_pb";
import { effectiveScrollMode, wheelReport } from "@/lib/wheel";
import { useSettingsStore } from "@/hooks/stores";
import { ScreenshotFormat } from "@/api/gen/system_pb";

import FilesPanel from "./FilesPanel";
import { KeyboardTracker, keyName, modifierNames } from "./hid";
import "./testui.css";

const REQUEST_ARMS = RequestSchema.oneofs.find(o => o.localName === "req")!.fields;
const PROPERTY_ARMS = PropertySchema.oneofs.find(o => o.localName === "prop")!.fields;

/** Properties set_property will accept: everything not annotated
 * [(leafkvm.read_only) = true] in proto.proto, keyed the way property
 * updates arrive — by JSON name. */
const SETTABLE = new Set(PROPERTY_ARMS.filter(f => !getOption(f, read_only)).map(f => f.jsonName));

/** Requests that still fall through to "not implemented yet" in dispatch.rs
 * (still sendable — that reply is worth testing). */
const UNIMPLEMENTED = new Set(["calibrate_resolution", "rustdesk_cm_action"]);

const DEFAULT_PAYLOADS: Record<string, unknown> = {
  request_property: { name: "system_metrics" },
  request_screenshot: { quality: 80, format: "SCREENSHOT_FORMAT_JPEG" },
  set_video_socket: { path: "/tmp/leafkvm-video.sock" },
  manual_auth_decision: { request_id: 1, approve: true, tier: "full" },
  run_macro: {
    script: btoa(
      "keyboard::set_tap_speed(20, 20);\ntap([Key::LEFT_SHIFT, Key::H]);\nwait_ms(100);\ntap([Key::I]);",
    ),
    paste: false,
  },
  list_files: { path: "" },
  read_file: { path: "", offset: 0, length: 0 },
  rename_file: { from: "", to: "", overwrite: false },
  delete_file: { path: "", recursive: false, partialUpload: false },
  begin_file_upload: { path: "", size: 0, overwrite: false },
  upload_file_chunk: { uploadId: "", offset: 0, data: "" },
  connect_wlan: { ssid: "", psk: "" },
  disconnect_wlan: { ssid: "" },
  forget_wlan: { ssid: "" },
  send_wol_packet: { macAddress: "00:11:22:33:44:55" },
};

interface LogEntry {
  time: string;
  tag: string;
  text: string;
}

function persisted(key: string, fallback: string): string {
  return localStorage.getItem(`test-ui.${key}`) ?? fallback;
}

function persist(key: string, value: string) {
  localStorage.setItem(`test-ui.${key}`, value);
}

export default function TestPanel() {
  const [client, setClient] = useState<KvmClient | null>(null);
  const [connecting, setConnecting] = useState(false);
  const [connectError, setConnectError] = useState("");

  // Connect form.
  const [baseUrl, setBaseUrl] = useState(() => persisted("baseUrl", ""));
  const [token, setToken] = useState(() => persisted("token", ""));
  const [tier, setTier] = useState(() => persisted("tier", ""));
  const [password, setPassword] = useState("");
  const [clientName, setClientName] = useState(() => persisted("name", "test-ui"));
  const [transport, setTransport] = useState<TransportKind>(
    () => persisted("transport", "websocket") as TransportKind,
  );
  const [wantVideo, setWantVideo] = useState(() => persisted("video", "true") === "true");
  const [wantAudio, setWantAudio] = useState(() => persisted("audio", "false") === "true");
  const manualAbort = useRef<AbortController | null>(null);
  const [manualPending, setManualPending] = useState(false);

  // Session state.
  const [log, setLog] = useState<LogEntry[]>([]);
  const [properties, setProperties] = useState<Map<string, JsonValue>>(new Map());
  const [screenshot, setScreenshot] = useState<{ url?: string; error?: string } | null>(null);

  // Bumped on every files_changed event; FilesPanel re-lists on change.
  const [filesTick, setFilesTick] = useState(0);

  // Request panel.
  const [selectedArm, setSelectedArm] = useState("request_property");
  const [payloads, setPayloads] = useState<Record<string, string>>({});
  const [lastResponse, setLastResponse] = useState("");

  const addLog = (tag: string, text: string) => {
    const entry = {
      time: new Date().toLocaleTimeString("en-GB"),
      tag,
      text: text.length > 3000 ? `${text.slice(0, 3000)}… (${text.length} chars)` : text,
    };
    setLog(old => [...old.slice(-499), entry]);
  };

  const handleEvent = (event: ProtoEvent) => {
    if (event.event.case === "filesChanged") {
      setFilesTick(t => t + 1);
    }
  };

  const showScreenshot = (response: Response, type: string) => {
    const { resp } = response;
    if (resp.case !== "requestScreenshot" && resp.case !== "error") return;
    setScreenshot(old => {
      if (old?.url) URL.revokeObjectURL(old.url);
      if (resp.case === "error") return { error: `${resp.value.message}: ${resp.value.detail}` };
      return {
        url: URL.createObjectURL(new Blob([resp.value.image.slice() as BufferSource], { type })),
      };
    });
  };

  const doConnect = async () => {
    setConnecting(true);
    setConnectError("");
    setLog([]);
    setProperties(new Map());
    try {
      const c = await connect({
        baseUrl,
        token,
        transport,
        media: { video: wantVideo, audio: wantAudio },
        handlers: {
          onProperty: (property: Property) => {
            const json = toJson(PropertySchema, property) as Record<string, JsonValue>;
            const name = Object.keys(json)[0];
            if (name) setProperties(old => new Map(old).set(name, json[name]));
            addLog("prop", JSON.stringify(json));
          },
          onEvent: (event: ProtoEvent) => {
            handleEvent(event);
            addLog("event", JSON.stringify(toJson(EventSchema, event)));
          },
          onClose: (reason: string) => {
            addLog("close", reason || "connection closed");
            setClient(null);
          },
        },
      });
      setClient(c);
      addLog("open", `connected via ${c.kind}`);
    } catch (e) {
      setConnectError(String(e));
    } finally {
      setConnecting(false);
    }
  };

  const doDisconnect = () => {
    client?.close();
    setClient(null);
  };

  const fetchToken = async () => {
    setConnectError("");
    try {
      const result = await passwordAuth(baseUrl, password, clientName);
      setToken(result.token);
      setTier(result.tier);
      persist("token", result.token);
      persist("tier", result.tier);
    } catch (e) {
      setConnectError(String(e));
    }
  };

  const toggleManualAuth = async () => {
    if (manualAbort.current) {
      manualAbort.current.abort();
      manualAbort.current = null;
      setManualPending(false);
      return;
    }
    setConnectError("");
    const controller = new AbortController();
    manualAbort.current = controller;
    setManualPending(true);
    try {
      const result = await manualAuth(baseUrl, clientName, controller.signal);
      setToken(result.token);
      setTier(result.tier);
      persist("token", result.token);
      persist("tier", result.tier);
    } catch (e) {
      if (!controller.signal.aborted) setConnectError(String(e));
    } finally {
      manualAbort.current = null;
      setManualPending(false);
    }
  };

  const payloadFor = (arm: string) =>
    payloads[arm] ?? JSON.stringify(DEFAULT_PAYLOADS[arm] ?? {}, null, 2);

  const sendRequest = async () => {
    if (!client) return;
    let request;
    try {
      const payload = JSON.parse(payloadFor(selectedArm));
      request = fromJson(RequestSchema, { [selectedArm]: payload });
    } catch (e) {
      setLastResponse(`payload error: ${e}`);
      return;
    }
    if (request.req.case === undefined) {
      setLastResponse("payload error: request arm did not parse");
      return;
    }
    addLog("send", `${selectedArm} ${JSON.stringify(toJson(RequestSchema, request))}`);
    const response: Response = await client.session.request(request.req);
    if (request.req.case === "requestScreenshot") {
      const png = request.req.value.format === ScreenshotFormat.PNG;
      showScreenshot(response, png ? "image/png" : "image/jpeg");
    }
    const text =
      response.resp.case === undefined
        ? "OK (empty response)"
        : JSON.stringify(toJson(ResponseSchema, response), null, 2);
    setLastResponse(text);
    addLog("resp", text.replaceAll("\n", " "));
  };

  const editProperty = (name: string, value: JsonValue) => {
    setSelectedArm("set_property");
    setPayloads(old => ({ ...old, set_property: JSON.stringify({ [name]: value }, null, 2) }));
  };

  if (!client) {
    return (
      <main>
        <h1>leafkvm test-ui</h1>
        <div className="panel connect">
          <label>
            server base URL <small>(empty = same origin / vite proxy)</small>
            <input
              value={baseUrl}
              onChange={e => {
                setBaseUrl(e.target.value);
                persist("baseUrl", e.target.value);
              }}
              placeholder="http://device:8080"
            />
          </label>
          <fieldset>
            <legend>get a token</legend>
            <label>
              client name
              <input
                value={clientName}
                onChange={e => {
                  setClientName(e.target.value);
                  persist("name", e.target.value);
                }}
              />
            </label>
            <label>
              password
              <input type="password" value={password} onChange={e => setPassword(e.target.value)} />
            </label>
            <div className="row">
              <button onClick={fetchToken} disabled={password === ""}>
                password → token
              </button>
              <button onClick={toggleManualAuth}>
                {manualPending
                  ? "waiting for on-screen approval… (cancel)"
                  : "manual auth (approve on device)"}
              </button>
            </div>
          </fieldset>
          <label>
            token {tier && <small>(tier: {tier})</small>}
            <input
              value={token}
              onChange={e => {
                setToken(e.target.value);
                persist("token", e.target.value);
              }}
              placeholder="paste or fetch above"
            />
          </label>
          <fieldset>
            <legend>session</legend>
            <div className="row">
              <label className="inline">
                <input
                  type="radio"
                  checked={transport === "websocket"}
                  onChange={() => {
                    setTransport("websocket");
                    persist("transport", "websocket");
                  }}
                />
                WebSocket (/api/ws + /api/rt)
              </label>
              <label className="inline">
                <input
                  type="radio"
                  checked={transport === "webrtc"}
                  onChange={() => {
                    setTransport("webrtc");
                    persist("transport", "webrtc");
                  }}
                />
                WebRTC (data channel + RTP)
              </label>
            </div>
            <div className="row">
              <label className="inline">
                <input
                  type="checkbox"
                  checked={wantVideo}
                  onChange={e => {
                    setWantVideo(e.target.checked);
                    persist("video", String(e.target.checked));
                  }}
                />
                video
              </label>
              <label className="inline">
                <input
                  type="checkbox"
                  checked={wantAudio}
                  onChange={e => {
                    setWantAudio(e.target.checked);
                    persist("audio", String(e.target.checked));
                  }}
                />
                audio
              </label>
            </div>
          </fieldset>
          <button className="primary" onClick={doConnect} disabled={connecting || token === ""}>
            {connecting ? "connecting…" : "connect"}
          </button>
          {connectError && <pre className="error">{connectError}</pre>}
        </div>
      </main>
    );
  }

  return (
    <main className="connected">
      <header>
        <h1>leafkvm test-ui</h1>
        <span className="badge">{client.kind}</span>
        {tier && <span className="badge">{tier}</span>}
        <button onClick={doDisconnect}>disconnect</button>
      </header>

      <div className="columns">
        <section className="panel">
          <h2>requests</h2>
          <div className="buttons">
            {REQUEST_ARMS.map(field => (
              <button
                key={field.name}
                className={
                  (field.name === selectedArm ? "selected " : "") +
                  (UNIMPLEMENTED.has(field.name) ? "stub" : "implemented")
                }
                title={`${field.message?.name ?? ""} (field ${field.number})${UNIMPLEMENTED.has(field.name) ? " — not implemented server-side" : ""}`}
                onClick={() => setSelectedArm(field.name)}
              >
                {field.name}
              </button>
            ))}
          </div>
          <label>
            payload (ProtoJSON for <code>{selectedArm}</code>)
            <textarea
              rows={8}
              value={payloadFor(selectedArm)}
              onChange={e => setPayloads(old => ({ ...old, [selectedArm]: e.target.value }))}
              spellCheck={false}
            />
          </label>
          <button className="primary" onClick={sendRequest}>
            send {selectedArm}
          </button>
          {lastResponse && <pre className="response">{lastResponse}</pre>}
        </section>

        <section className="panel">
          <h2>
            properties <small>({properties.size})</small>
          </h2>
          <div className="properties">
            {[...properties.keys()].sort().map(name => (
              <details key={name}>
                <summary>
                  {name}
                  {SETTABLE.has(name) && (
                    <button
                      className="mini"
                      onClick={e => {
                        e.preventDefault();
                        editProperty(name, properties.get(name)!);
                      }}
                    >
                      edit → set_property
                    </button>
                  )}
                </summary>
                <pre>{JSON.stringify(properties.get(name), null, 2)}</pre>
              </details>
            ))}
          </div>
        </section>

        <section className="panel">
          <MediaInputPanel client={client} addLog={addLog} />
          <h2>screenshot</h2>
          {screenshot?.error && <pre className="error">{screenshot.error}</pre>}
          {screenshot?.url && <img src={screenshot.url} alt="target screenshot" />}
          {!screenshot && (
            <p>
              <small>send request_screenshot; the JPEG arrives in the response</small>
            </p>
          )}
        </section>
      </div>

      <FilesPanel
        client={client}
        baseUrl={baseUrl}
        token={token}
        changedTick={filesTick}
        space={properties.get("fileStoreSpace")}
        addLog={addLog}
      />

      <section className="panel">
        <h2>
          log <small>({log.length})</small>{" "}
          <button className="mini" onClick={() => setLog([])}>
            clear
          </button>
        </h2>
        <div className="log">
          {log.map((entry, i) => (
            <div key={i}>
              <span className="time">{entry.time}</span>
              <span className={`tag tag-${entry.tag}`}>{entry.tag}</span>
              <span className="text">{entry.text}</span>
            </div>
          ))}
        </div>
      </section>
    </main>
  );
}

/** One tally per InputReport arm, all zero. */
function zeroCounters(): Record<InputReportInit["case"], number> {
  return { keyboard: 0, absMouse: 0, relMouse: 0, wheel: 0 };
}

/** Media display plus the dedicated HID pipe: a switch opens the input
 * transport (second WebSocket / input* data channels) and overlays a
 * capture surface on the video — focus it and keys, pointer and wheel go
 * to the guest. Without video the same surface renders as a bare pad. */
function MediaInputPanel({
  client,
  addLog,
}: {
  client: KvmClient;
  addLog: (tag: string, text: string) => void;
}) {
  const videoRef = useRef<HTMLVideoElement>(null);
  const overlayRef = useRef<HTMLDivElement>(null);
  const [stats, setStats] = useState<Record<string, string | number>>({});

  const senderRef = useRef<InputSender | null>(null);
  const trackerRef = useRef<KeyboardTracker | null>(null);
  // Counted in an event handler at report rate, so they live in a ref; the
  // 1 s stats interval below snapshots them into state for display.
  const counters = useRef(zeroCounters());
  const [sent, setSent] = useState(zeroCounters);
  const [enabled, setEnabled] = useState(false);
  const [opening, setOpening] = useState(false);
  const [mouseMode, setMouseMode] = useState<"abs" | "rel">(
    () => persisted("mouseMode", "abs") as "abs" | "rel",
  );
  const [locked, setLocked] = useState(false);
  const [held, setHeld] = useState({ modifier: 0, keys: [] as number[] });

  const sendReport = (report: InputReportInit) => {
    const sender = senderRef.current;
    if (!sender) return;
    counters.current[report.case] += 1;
    sender.send(report);
  };

  const disable = (sendReleases: boolean) => {
    if (document.pointerLockElement === overlayRef.current) document.exitPointerLock();
    if (sendReleases) trackerRef.current?.releaseAll();
    senderRef.current?.close();
    senderRef.current = null;
    trackerRef.current = null;
    setEnabled(false);
    setHeld({ modifier: 0, keys: [] });
  };

  const enable = async () => {
    setOpening(true);
    try {
      const sender = await client.openInput(reason => {
        addLog("close", `input pipe: ${reason}`);
        disable(false); // the pipe is already gone; the server released our keys
      });
      senderRef.current = sender;
      trackerRef.current = new KeyboardTracker(sendReport, (modifier, keys) =>
        setHeld({ modifier, keys }),
      );
      counters.current = zeroCounters();
      setSent(zeroCounters());
      setEnabled(true);
      addLog("open", `input pipe open (${client.kind})`);
    } catch (e) {
      addLog("close", `input pipe failed: ${e}`);
    } finally {
      setOpening(false);
    }
  };

  useEffect(() => {
    if (videoRef.current && client.media) {
      videoRef.current.srcObject = client.media.stream;
    }
    // Also publishes the input counters, which are tallied in a ref.
    const timer = setInterval(() => {
      setStats(client.media?.stats() ?? {});
      setSent({ ...counters.current });
    }, 1000);
    return () => clearInterval(timer);
  }, [client]);

  // Teardown on unmount (disconnect): release keys, close the pipe.
  useEffect(
    () => () => {
      trackerRef.current?.releaseAll();
      senderRef.current?.close();
    },
    [],
  );

  useEffect(() => {
    if (!enabled) return;
    const onLockChange = () => {
      const isLocked = document.pointerLockElement === overlayRef.current;
      setLocked(isLocked);
      if (!isLocked) sendReport({ case: "relMouse", value: { dx: 0, dy: 0, buttons: 0 } });
    };
    document.addEventListener("pointerlockchange", onLockChange);
    return () => document.removeEventListener("pointerlockchange", onLockChange);
  }, [enabled]);

  // React registers onWheel as passive, so preventDefault (keep the page
  // from scrolling) needs a native listener.
  useEffect(() => {
    const overlay = overlayRef.current;
    if (!enabled || !overlay) return;
    const onWheel = (e: WheelEvent) => {
      e.preventDefault();
      const { scrollMode, scrollSensitivity } = useSettingsStore.getState();
      const relative = mouseMode === "rel";
      const mode = effectiveScrollMode(relative ? "relative" : "absolute", scrollMode);
      const report = wheelReport(e, mode, scrollSensitivity[mode], relative);
      if (report.wheelX !== 0 || report.wheelY !== 0) {
        sendReport({ case: "wheel", value: report });
      }
    };
    overlay.addEventListener("wheel", onWheel, { passive: false });
    return () => overlay.removeEventListener("wheel", onWheel);
  }, [enabled, mouseMode]);

  const sendMouse = (e: React.PointerEvent<HTMLDivElement>) => {
    const buttons = e.buttons & 0x1f;
    if (mouseMode === "rel") {
      if (document.pointerLockElement === e.currentTarget) {
        sendReport({ case: "relMouse", value: { dx: e.movementX, dy: e.movementY, buttons } });
      }
      return;
    }
    const rect = e.currentTarget.getBoundingClientRect();
    const clamp01 = (v: number) => Math.min(1, Math.max(0, v));
    sendReport({
      case: "absMouse",
      value: {
        x: Math.round(clamp01((e.clientX - rect.left) / rect.width) * 32767),
        y: Math.round(clamp01((e.clientY - rect.top) / rect.height) * 32767),
        buttons,
      },
    });
  };

  const onPointerDown = (e: React.PointerEvent<HTMLDivElement>) => {
    e.currentTarget.focus();
    e.preventDefault();
    if (mouseMode === "rel" && document.pointerLockElement !== e.currentTarget) {
      e.currentTarget.requestPointerLock(); // this click acquires the lock, not the guest
      return;
    }
    e.currentTarget.setPointerCapture(e.pointerId); // track drags past the edge
    sendMouse(e);
  };

  const heldNames = [...modifierNames(held.modifier), ...held.keys.map(keyName)];

  const overlay = enabled && (
    <div
      ref={overlayRef}
      className={"input-overlay" + (client.media ? "" : " pad")}
      tabIndex={0}
      title="focus to capture keyboard; pointer and wheel go to the guest"
      onPointerDown={onPointerDown}
      onPointerMove={sendMouse}
      onPointerUp={sendMouse}
      onKeyDown={e => {
        if (trackerRef.current?.down(e.code)) e.preventDefault();
      }}
      onKeyUp={e => {
        if (trackerRef.current?.up(e.code)) e.preventDefault();
      }}
      onBlur={() => trackerRef.current?.releaseAll()}
      onContextMenu={e => e.preventDefault()}
    >
      {!client.media && <small>input pad (no video) — click to focus</small>}
    </div>
  );

  return (
    <>
      <h2>
        input
        <label className="inline switch">
          <input
            type="checkbox"
            checked={enabled}
            disabled={opening}
            onChange={e => (e.target.checked ? enable() : disable(true))}
          />
          {opening ? "opening…" : "capture"}
        </label>
      </h2>
      {enabled && (
        <>
          <div className="row">
            <label className="inline">
              <input
                type="radio"
                checked={mouseMode === "abs"}
                onChange={() => {
                  setMouseMode("abs");
                  persist("mouseMode", "abs");
                  if (document.pointerLockElement === overlayRef.current)
                    document.exitPointerLock();
                }}
              />
              abs mouse
            </label>
            <label className="inline">
              <input
                type="radio"
                checked={mouseMode === "rel"}
                onChange={() => {
                  setMouseMode("rel");
                  persist("mouseMode", "rel");
                }}
              />
              rel mouse{" "}
              {mouseMode === "rel" && (
                <small>{locked ? "(locked — Esc releases)" : "(click surface to lock)"}</small>
              )}
            </label>
            <button className="mini" onClick={() => trackerRef.current?.releaseAll()}>
              release all keys
            </button>
          </div>
          <p className="stats">
            <span>held: {heldNames.length > 0 ? heldNames.join(" ") : "—"}</span>
            <span>
              sent: kbd {sent.keyboard} · abs {sent.absMouse} · rel {sent.relMouse} · wheel{" "}
              {sent.wheel}
            </span>
          </p>
        </>
      )}
      {!client.media && overlay}
      {client.media && (
        <>
          <h2>media</h2>
          <div className="video-wrap">
            <video ref={videoRef} autoPlay playsInline controls={!enabled} muted />
            {overlay}
          </div>
          <p className="stats">
            {Object.entries(stats).map(([k, v]) => (
              <span key={k}>
                {k}: {v}{" "}
              </span>
            ))}
          </p>
        </>
      )}
    </>
  );
}
