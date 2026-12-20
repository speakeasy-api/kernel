import { useEffect, useRef, useState } from "react";
import { cancel, checkPermissions, Format, openAppSettings, requestPermissions, scan } from "@tauri-apps/plugin-barcode-scanner";

async function decode(source: CanvasImageSource, width: number, height: number) {
  const { default: jsQR } = await import("jsqr");
  const canvas = document.createElement("canvas");
  const scale = Math.min(1, 1400 / Math.max(width, height));
  canvas.width = Math.round(width * scale);
  canvas.height = Math.round(height * scale);
  const context = canvas.getContext("2d")!;
  context.drawImage(source, 0, 0, canvas.width, canvas.height);
  const image = context.getImageData(0, 0, canvas.width, canvas.height);
  return jsQR(image.data, image.width, image.height)?.data;
}

export function PairScanner({ mobile, join }: { mobile: boolean; join: (code: string) => Promise<void> }) {
  const [scanning, setScanning] = useState(false);
  const [error, setError] = useState("");
  const [denied, setDenied] = useState(false);
  const video = useRef<HTMLVideoElement>(null);
  const file = useRef<HTMLInputElement>(null);
  const active = useRef(false);
  const onScan = useRef(join);
  onScan.current = join;

  useEffect(() => {
    if (!scanning) return;
    active.current = true;
    let stream: MediaStream | undefined;
    let disposed = false;
    async function read() {
      if (mobile) {
        let permission = await checkPermissions();
        if (permission.startsWith("prompt")) permission = await requestPermissions();
        if (disposed) return;
        if (permission !== "granted") {
          setDenied(true);
          throw new Error("Allow camera access in Settings, or choose a QR image.");
        }
        document.body.classList.add("pair-scanning");
        return (await scan({ windowed: true, formats: [Format.QRCode] })).content;
      }
      if (!navigator.mediaDevices?.getUserMedia) throw new Error("No camera available. Choose a QR image instead.");
      stream = await navigator.mediaDevices.getUserMedia({ video: true, audio: false });
      if (disposed) {
        stream.getTracks().forEach(track => track.stop());
        return;
      }
      const preview = video.current!;
      preview.srcObject = stream;
      await preview.play();
      while (!disposed) {
        const code = await decode(preview, preview.videoWidth, preview.videoHeight);
        if (code) return code;
        await new Promise(resolve => setTimeout(resolve, 180));
      }
    }
    void read().then(code => {
      if (!disposed && code) {
        active.current = false;
        setScanning(false);
        void onScan.current(code);
      }
    }).catch(reason => {
      if (disposed) return;
      setError(String(reason).replace(/^Error: /, ""));
      setScanning(false);
    });
    return () => {
      disposed = true;
      stream?.getTracks().forEach(track => track.stop());
      if (mobile && document.body.classList.contains("pair-scanning")) {
        document.body.classList.remove("pair-scanning");
        if (active.current) void cancel().catch(() => {});
      }
    };
  }, [scanning, mobile]);

  async function load(image: File) {
    setError("");
    try {
      const bitmap = await createImageBitmap(image);
      const code = await decode(bitmap, bitmap.width, bitmap.height).finally(() => bitmap.close());
      if (!code) throw new Error("No QR code found. Choose a clear image of the whole code.");
      await join(code);
    } catch (reason) { setError(String(reason)); }
  }

  if (scanning) return <div className="pair-camera">
    {!mobile && <video ref={video} muted playsInline />}
    <strong>Scan the code in Kernel</strong>
    <div className="pair-guide" />
    <button onClick={() => setScanning(false)}>Cancel scan</button>
  </div>;
  return <>
    <button className={mobile ? "primary" : ""} onClick={() => { setError(""); setScanning(true); }}>
      <svg aria-hidden width="18" height="18" viewBox="0 0 18 18" fill="none" stroke="currentColor" strokeWidth="1.5">
        <path d="M1 6V1h5m6 0h5v5m0 6v5h-5m-6 0H1v-5M4 9h10" />
      </svg> Scan QR code
    </button>
    <input hidden type="file" accept="image/png,image/jpeg,image/webp" ref={file} onChange={event => {
      const image = event.target.files?.[0];
      event.target.value = "";
      if (image) void load(image);
    }} />
    <button className="quiet" onClick={() => file.current?.click()}>Choose a QR image</button>
    {error && <p role="alert">{error}</p>}
    {denied && <button onClick={() => void openAppSettings()}>Open Settings</button>}
  </>;
}
