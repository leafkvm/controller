import {
  Fragment,
  useCallback,
  useEffect,
  useRef,
  useState,
  type CSSProperties,
  type PointerEvent,
} from "react";
import { useTranslation } from "react-i18next";

import TextRecognitionPanel from "@/components/TextRecognitionPanel";
import type { OcrLine } from "@/api/gen/ocr_pb";
import { useSettingsStore } from "@/hooks/stores";
import {
  exitTextRecognition,
  recognizeRegion,
  useTextRecognition,
  type FrameRect,
  type OcrResult,
} from "@/hooks/useTextRecognition";
import { cx } from "@/tv";

interface Point {
  x: number;
  y: number;
}

/** A smaller drag, in CSS pixels either way, is a click and reads nothing. */
const MIN_DRAG = 4;

const clamp = (value: number) => Math.min(Math.max(value, 0), 1);

/** The rectangle two corners span. */
function spanned(a: Point, b: Point): FrameRect {
  return {
    x: Math.min(a.x, b.x),
    y: Math.min(a.y, b.y),
    width: Math.abs(a.x - b.x),
    height: Math.abs(a.y - b.y),
  };
}

/** The font text is laid in, and measured in. */
const LAYER_FONT = "sans-serif";
/** Glyphs of this many line heights: the quads hold some margin. */
const FONT_FILL = 0.8;
/** Quads slanted less than this (radians) are laid level. Text on screen
 * is level; a quad (the smallest rotated rectangle around a text area the
 * detector found) leans a degree or two where an icon or uneven letters
 * widen one end. */
const LEVEL_BELOW = (3 * Math.PI) / 180;

let measuring: CanvasRenderingContext2D | null = null;

/** The width of `text` in LAYER_FONT, per pixel of font size. */
function textWidthPerPx(text: string): number {
  measuring ??= document.createElement("canvas").getContext("2d");
  if (!measuring) return 0;
  measuring.font = `100px ${LAYER_FONT}`;
  return measuring.measureText(text).width / 100;
}

/**
 * One line of text laid over its quad. Lengths are fractions of the frame
 * (the layer has its aspect ratio): left/top in %, font size and line height
 * in cqh of the layer. The glyphs are FONT_FILL of the quad's height, and
 * stretched along its top edge to its width, so selections line up with the
 * text in the picture; turned with the edge for a quad slanted LEVEL_BELOW or
 * more, and laid level on its centre for one slanted less.
 */
function TextLine({ line, width, height }: { line: OcrLine; width: number; height: number }) {
  const [topLeft, topRight, , bottomLeft] = line.quad;
  if (!line.text || !topLeft || !topRight || !bottomLeft) return null;
  const length = Math.hypot(topRight.x - topLeft.x, topRight.y - topLeft.y);
  const thickness = Math.hypot(bottomLeft.x - topLeft.x, bottomLeft.y - topLeft.y);
  const fontSize = thickness * FONT_FILL;
  const natural = textWidthPerPx(line.text) * fontSize;
  const stretch = natural > 0 ? length / natural : 1;
  const slant = Math.atan2(topRight.y - topLeft.y, topRight.x - topLeft.x);
  const level = Math.abs(slant) < LEVEL_BELOW;
  const angle = level ? 0 : slant;
  // The centre of the rectangle: the middle of a diagonal.
  const centre = { x: (topRight.x + bottomLeft.x) / 2, y: (topRight.y + bottomLeft.y) / 2 };
  const origin = level ? { x: centre.x - length / 2, y: centre.y - thickness / 2 } : topLeft;
  return (
    <div
      style={{
        left: `${(origin.x / width) * 100}%`,
        top: `${(origin.y / height) * 100}%`,
        fontSize: `${(fontSize / height) * 100}cqh`,
        lineHeight: `${(thickness / height) * 100}cqh`,
        transform: `rotate(${angle}rad) scaleX(${stretch})`,
      }}
      className="absolute origin-top-left whitespace-pre"
    >
      {line.text}
    </div>
  );
}

/** The text read from the whole frame, like a PDF viewer's text layer:
 * real text over the picture, tinted white as the user set it, one block per
 * line in reading order, to select and copy. The lines are out of the flow:
 * line breaks between them (in the flow, and empty) make a selection across
 * lines copy as lines. */
function TextLayer({ result, label }: { result: OcrResult; label: string }) {
  const tint = useSettingsStore(state => state.textRecognitionTint);
  return (
    <div
      role="group"
      aria-label={label}
      style={{
        containerType: "size",
        fontFamily: LAYER_FONT,
        backgroundColor: `rgb(255 255 255 / ${tint})`,
      }}
      className="absolute inset-0 cursor-text overflow-hidden text-gray-900 select-text selection:bg-blue-500/40 selection:text-gray-900"
    >
      {result.lines.map((line, i) => (
        <Fragment key={i}>
          {i > 0 && <br />}
          <TextLine line={line} width={result.width} height={result.height} />
        </Fragment>
      ))}
    </div>
  );
}

/**
 * Text recognition over the video. The frozen frame is laid out as the
 * video is: in the video element's box (`bounds`), fitted like its
 * object-contain, so it lines up with what was on screen. Covering the
 * video, it keeps the pointer from it; WebRTCVideo stops the keyboard.
 * Mounted only while text recognition is on. Points and regions are
 * fractions of the frame, which fit the copy on screen and the device's
 * snapshot alike.
 *
 * Region mode: a region dragged over the picture is read, and the lines
 * found are outlined. Overlay mode: the whole frame is read and its text
 * laid over the picture; the pointer selects text.
 */
export default function TextRecognitionOverlay({ bounds }: { bounds: CSSProperties | null }) {
  const { t } = useTranslation();
  const { phase, mode, picture, region, result } = useTextRecognition();
  const pictureRef = useRef<HTMLDivElement>(null);
  const [drag, setDrag] = useState<{ from: Point; to: Point } | null>(null);
  const dragging = mode === "region" && phase === "frozen";

  // Escape leaves at any point. Dialogs and the action bar keep their keys.
  useEffect(() => {
    const onKeyDown = (e: KeyboardEvent) => {
      if (e.key !== "Escape" || e.defaultPrevented) return;
      e.preventDefault();
      exitTextRecognition();
    };
    document.addEventListener("keydown", onKeyDown);
    return () => document.removeEventListener("keydown", onKeyDown);
  }, []);

  const frameLabel = t("TextRecognition.Frame");
  // A copy of a frame (on screen, or the snapshot's) is a canvas made
  // outside React.
  const mountCopy = useCallback(
    (host: HTMLDivElement | null) => {
      if (!host || !picture || picture.source === "device") return;
      const { canvas } = picture;
      canvas.setAttribute("aria-label", frameLabel);
      host.replaceChildren(canvas);
      return () => canvas.remove();
    },
    [picture, frameLabel],
  );

  /** Where the pointer is on the frame, held to its edges. */
  const toFrame = (e: PointerEvent): Point | null => {
    const box = pictureRef.current?.getBoundingClientRect();
    if (!box?.width || !box.height) return null;
    return {
      x: clamp((e.clientX - box.left) / box.width),
      y: clamp((e.clientY - box.top) / box.height),
    };
  };

  const onPointerUp = (e: PointerEvent) => {
    const box = pictureRef.current?.getBoundingClientRect();
    if (!drag || !box) return;
    setDrag(null);
    const rect = spanned(drag.from, toFrame(e) ?? drag.to);
    if (rect.width * box.width < MIN_DRAG || rect.height * box.height < MIN_DRAG) return;
    recognizeRegion(rect);
  };

  const selection = mode === "region" ? (drag ? spanned(drag.from, drag.to) : region) : null;

  const renderFrame = ({ width, height }: { width: number; height: number }) => (
    <div
      ref={pictureRef}
      style={{
        aspectRatio: `${width} / ${height}`,
        width: `min(100cqw, calc(100cqh * ${width} / ${height}))`,
      }}
      className="relative ring-2 ring-blue-500"
    >
      {picture?.source === "device" ? (
        <img
          src={picture.url}
          alt={frameLabel}
          data-source="device"
          draggable={false}
          className="absolute inset-0 h-full w-full"
        />
      ) : (
        <div ref={mountCopy} className="absolute inset-0" />
      )}
      {mode === "region" && (
        <svg
          viewBox="0 0 1 1"
          preserveAspectRatio="none"
          className="pointer-events-none absolute inset-0 h-full w-full"
        >
          {selection && (
            <path
              fillRule="evenodd"
              className="fill-black/40"
              d={`M0 0H1V1H0Z M${selection.x} ${selection.y}h${selection.width}v${selection.height}h${-selection.width}Z`}
            />
          )}
          {!drag &&
            result?.lines.map((line, i) => (
              <polygon
                key={i}
                points={line.quad
                  .map(p => `${p.x / result.width},${p.y / result.height}`)
                  .join(" ")}
                vectorEffect="non-scaling-stroke"
                className="fill-amber-400/15 stroke-amber-400 stroke-[1.5]"
              />
            ))}
          {selection && (
            <rect
              {...selection}
              vectorEffect="non-scaling-stroke"
              className="fill-none stroke-blue-500 stroke-2"
            />
          )}
        </svg>
      )}
      {mode === "overlay" && !!result?.lines.length && (
        <TextLayer result={result} label={t("TextRecognition.Result")} />
      )}
    </div>
  );

  return (
    <div
      style={{ ...bounds, containerType: "size" }}
      className={cx(
        "absolute flex items-center justify-center select-none",
        mode === "region" && "touch-none",
        !picture ? "cursor-progress" : dragging && "cursor-crosshair",
        { "inset-0": !bounds },
      )}
      onPointerDown={e => {
        if (!dragging || e.button !== 0) return;
        const at = toFrame(e);
        if (!at) return;
        e.preventDefault();
        e.currentTarget.setPointerCapture(e.pointerId);
        setDrag({ from: at, to: at });
      }}
      onPointerMove={e => {
        if (!drag) return;
        const at = toFrame(e);
        if (at) setDrag({ ...drag, to: at });
      }}
      onPointerUp={onPointerUp}
      onPointerCancel={() => setDrag(null)}
      // The text laid over the picture keeps the browser's menu (Copy).
      onContextMenu={mode === "region" ? e => e.preventDefault() : undefined}
    >
      {picture && renderFrame(picture)}
      <TextRecognitionPanel
        // The panel goes to the half the region is not in.
        atBottom={!!region && region.y + region.height / 2 < 0.5}
      />
    </div>
  );
}
