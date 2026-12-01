import { useEffect, useRef, useState } from "react";
import { useTranslation } from "react-i18next";

import { useKvmConnection } from "@/hooks/useKvmClient";

/** Plays the session's audio stream, muted until the user asks for sound.
 * The caller renders one hidden `<audio ref={audioRef}>` while `enabled`. */
export function useAudioPlayback(enabled: boolean) {
  const { t } = useTranslation();
  const stream = useKvmConnection(state => state.audioStream);
  const audioRef = useRef<HTMLAudioElement | null>(null);
  const [muted, setMuted] = useState(true);
  const [toggled, setToggled] = useState(false);

  useEffect(() => {
    const audio = audioRef.current;
    if (!enabled || !audio || !stream) return;
    audio.srcObject = stream;
    audio.muted = muted;
    audio.play().catch(err => {
      console.error("Error playing audio stream:", err);
    });
  }, [enabled, stream, muted]);

  const status = !muted
    ? t("AudioCard.Playing")
    : toggled
      ? t("AudioCard.Muted")
      : t("AudioCard.ClickToPlay");

  const toggle = () => {
    setMuted(!muted);
    setToggled(true);
  };

  return { audioRef, muted, status, toggle };
}
