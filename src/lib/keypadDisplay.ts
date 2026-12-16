import { invoke } from "@tauri-apps/api/core";

export interface KeypadImageLike {
  id: string;
  base64: string;
}

export interface TileImagePosition {
  row: number;
  col: number;
  rows: number;
  cols: number;
}

export type TileImageMappingLike = {
  [tileIndex: number]: {
    imageId: string;
    position?: TileImagePosition;
  };
};

// Matches MXKeypadDevice::SCREEN_WIDTH / KEY_SIZE / GAP_SIZE in mx_keypad_device.h
const KEY_SIZE = 118;
const GAP_SIZE = 40;
const SCREEN_SIZE = KEY_SIZE * 3 + GAP_SIZE * 2; // 434
const MAX_SCREEN_JPEG_BYTES = 56_000; // Safely under the 65535-byte protocol header limit

const decodedImageCache = new Map<string, Promise<HTMLImageElement>>();
const screenJpegCache = new Map<string, string>();

let reusableScreenCanvas: HTMLCanvasElement | null = null;
let reusableTileCanvas: HTMLCanvasElement | null = null;
let blankTileJpegBase64: string | null = null;
let blankScreenJpegBase64: string | null = null;

function imageCacheKey(image: KeypadImageLike): string {
  return `${image.id}:${image.base64.length}:${image.base64.slice(-24)}`;
}

function getReusableCanvas(size: number, isScreen: boolean): HTMLCanvasElement {
  let canvas = isScreen ? reusableScreenCanvas : reusableTileCanvas;
  if (!canvas) {
    canvas = document.createElement("canvas");
    canvas.width = size;
    canvas.height = size;
    if (isScreen) {
      reusableScreenCanvas = canvas;
    } else {
      reusableTileCanvas = canvas;
    }
  }
  return canvas;
}

function loadDecodedImage(image: KeypadImageLike): Promise<HTMLImageElement> {
  const key = imageCacheKey(image);
  const cached = decodedImageCache.get(key);
  if (cached) {
    return cached;
  }

  const promise = new Promise<HTMLImageElement>((resolve, reject) => {
    const img = new Image();
    img.onload = () => resolve(img);
    img.onerror = (err) => {
      decodedImageCache.delete(key);
      reject(err);
    };
    img.src = image.base64;
  });

  if (decodedImageCache.size >= 128) {
    const oldestKey = decodedImageCache.keys().next().value;
    if (oldestKey !== undefined) {
      decodedImageCache.delete(oldestKey);
    }
  }
  decodedImageCache.set(key, promise);
  return promise;
}

function drawTileToContext(
  ctx: CanvasRenderingContext2D,
  img: HTMLImageElement,
  dx: number,
  dy: number,
  slicePosition?: TileImagePosition
) {
  if (slicePosition && slicePosition.cols > 0 && slicePosition.rows > 0) {
    const sourceWidth = img.width / slicePosition.cols;
    const sourceHeight = img.height / slicePosition.rows;
    const sourceX = slicePosition.col * sourceWidth;
    const sourceY = slicePosition.row * sourceHeight;
    ctx.drawImage(
      img,
      sourceX,
      sourceY,
      sourceWidth,
      sourceHeight,
      dx,
      dy,
      KEY_SIZE,
      KEY_SIZE
    );
  } else {
    ctx.drawImage(img, dx, dy, KEY_SIZE, KEY_SIZE);
  }
}

function encodeCanvasJpegBase64(canvas: HTMLCanvasElement, quality: number): string {
  const dataUrl = canvas.toDataURL("image/jpeg", quality);
  const commaIdx = dataUrl.indexOf(",");
  return commaIdx >= 0 ? dataUrl.slice(commaIdx + 1) : dataUrl;
}

export function getBlankTileJpegBase64(): string {
  if (blankTileJpegBase64) {
    return blankTileJpegBase64;
  }
  const canvas = getReusableCanvas(KEY_SIZE, false);
  const ctx = canvas.getContext("2d");
  if (!ctx) {
    return "";
  }
  ctx.fillStyle = "#000000";
  ctx.fillRect(0, 0, KEY_SIZE, KEY_SIZE);
  blankTileJpegBase64 = encodeCanvasJpegBase64(canvas, 0.8);
  return blankTileJpegBase64;
}

async function encodeSingleTileJpegBase64(
  image: KeypadImageLike,
  slicePosition?: TileImagePosition
): Promise<string> {
  const img = await loadDecodedImage(image);
  const canvas = getReusableCanvas(KEY_SIZE, false);
  const ctx = canvas.getContext("2d");
  if (!ctx) {
    throw new Error("Failed to get 2D canvas context");
  }
  ctx.fillStyle = "#000000";
  ctx.fillRect(0, 0, KEY_SIZE, KEY_SIZE);
  drawTileToContext(ctx, img, 0, 0, slicePosition);
  return encodeCanvasJpegBase64(canvas, 0.85);
}

function buildScreenCacheKey(
  tileImageMappings: TileImageMappingLike,
  imageById: Map<string, KeypadImageLike>
): string {
  const parts: string[] = [];
  for (let i = 0; i < 9; i++) {
    const mapping = tileImageMappings[i];
    if (!mapping) {
      parts.push("");
      continue;
    }
    const img = imageById.get(mapping.imageId);
    if (!img) {
      parts.push("");
      continue;
    }
    const pos = mapping.position
      ? `${mapping.position.row},${mapping.position.col},${mapping.position.rows},${mapping.position.cols}`
      : "";
    parts.push(`${imageCacheKey(img)}@${pos}`);
  }
  return parts.join("|");
}

async function renderScreenJpegBase64(
  tileImageMappings: TileImageMappingLike,
  imageById: Map<string, KeypadImageLike>
): Promise<string> {
  const cacheKey = buildScreenCacheKey(tileImageMappings, imageById);
  const cached = screenJpegCache.get(cacheKey);
  if (cached) {
    return cached;
  }

  // Decode all unique referenced images in parallel before painting.
  const tileTargets: Array<{
    index: number;
    image: KeypadImageLike;
    position?: TileImagePosition;
  }> = [];
  const uniqueImages = new Map<string, KeypadImageLike>();

  for (let i = 0; i < 9; i++) {
    const mapping = tileImageMappings[i];
    if (!mapping) continue;
    const image = imageById.get(mapping.imageId);
    if (!image) continue;
    tileTargets.push({ index: i, image, position: mapping.position });
    uniqueImages.set(imageCacheKey(image), image);
  }

  const decodedEntries = await Promise.all(
    Array.from(uniqueImages.entries()).map(async ([key, img]) => {
      try {
        return [key, await loadDecodedImage(img)] as const;
      } catch (err) {
        console.error(`Failed to decode keypad image ${img.id}:`, err);
        return [key, null] as const;
      }
    })
  );
  const decodedByKey = new Map<string, HTMLImageElement | null>(decodedEntries);

  const canvas = getReusableCanvas(SCREEN_SIZE, true);
  const ctx = canvas.getContext("2d");
  if (!ctx) {
    throw new Error("Failed to get 2D canvas context for keypad screen");
  }

  ctx.fillStyle = "#000000";
  ctx.fillRect(0, 0, SCREEN_SIZE, SCREEN_SIZE);

  for (const target of tileTargets) {
    const decoded = decodedByKey.get(imageCacheKey(target.image));
    if (!decoded) continue;
    const row = Math.floor(target.index / 3);
    const col = target.index % 3;
    const dx = col * (KEY_SIZE + GAP_SIZE);
    const dy = row * (KEY_SIZE + GAP_SIZE);
    drawTileToContext(ctx, decoded, dx, dy, target.position);
  }

  let jpegBase64 = encodeCanvasJpegBase64(canvas, 0.82);
  if (jpegBase64.length * 0.75 > MAX_SCREEN_JPEG_BYTES) {
    jpegBase64 = encodeCanvasJpegBase64(canvas, 0.68);
  }
  if (jpegBase64.length * 0.75 > MAX_SCREEN_JPEG_BYTES) {
    jpegBase64 = encodeCanvasJpegBase64(canvas, 0.55);
  }

  if (screenJpegCache.size >= 32) {
    const oldestKey = screenJpegCache.keys().next().value;
    if (oldestKey !== undefined) {
      screenJpegCache.delete(oldestKey);
    }
  }
  screenJpegCache.set(cacheKey, jpegBase64);
  return jpegBase64;
}

export function getBlankScreenJpegBase64(): string {
  if (blankScreenJpegBase64) {
    return blankScreenJpegBase64;
  }
  const canvas = getReusableCanvas(SCREEN_SIZE, true);
  const ctx = canvas.getContext("2d");
  if (!ctx) {
    return "";
  }
  ctx.fillStyle = "#000000";
  ctx.fillRect(0, 0, SCREEN_SIZE, SCREEN_SIZE);
  blankScreenJpegBase64 = encodeCanvasJpegBase64(canvas, 0.75);
  return blankScreenJpegBase64;
}

export async function renderKeypadScreenJpegBase64(
  tileImageMappings: TileImageMappingLike,
  imageLibrary: KeypadImageLike[]
): Promise<string> {
  const imageById = new Map<string, KeypadImageLike>();
  for (const img of imageLibrary) {
    imageById.set(img.id, img);
  }
  return renderScreenJpegBase64(tileImageMappings, imageById);
}

export async function syncKeypadScreen(
  tileImageMappings: TileImageMappingLike,
  imageLibrary: KeypadImageLike[]
): Promise<void> {
  const imageById = new Map<string, KeypadImageLike>();
  for (const img of imageLibrary) {
    imageById.set(img.id, img);
  }

  const screenJpegBase64 = await renderScreenJpegBase64(tileImageMappings, imageById);
  try {
    const ok = await invoke<boolean>("set_screen_image", {
      jpegBase64: screenJpegBase64,
    });
    if (ok) {
      return;
    }
  } catch (err) {
    console.warn("Full-screen keypad upload failed, falling back to batched per-key upload:", err);
  }

  // Fallback: single batched IPC call for all 9 keys
  const blank = getBlankTileJpegBase64();
  const updates = await Promise.all(
    Array.from({ length: 9 }, async (_, keyIndex) => {
      const mapping = tileImageMappings[keyIndex];
      const image = mapping ? imageById.get(mapping.imageId) : undefined;
      if (!image) {
        return { keyIndex, jpegBase64: blank };
      }
      try {
        const jpegBase64 = await encodeSingleTileJpegBase64(image, mapping.position);
        return { keyIndex, jpegBase64 };
      } catch {
        return { keyIndex, jpegBase64: blank };
      }
    })
  );

  await invoke<boolean>("set_key_images", { updates });
}

export async function sendSingleKeypadTile(
  keyIndex: number,
  image: KeypadImageLike,
  slicePosition?: TileImagePosition
): Promise<void> {
  if (keyIndex < 0 || keyIndex > 8) return;
  const jpegBase64 = await encodeSingleTileJpegBase64(image, slicePosition);
  await invoke<boolean>("set_key_image", { keyIndex, jpegBase64 });
}

export async function clearSingleKeypadTile(keyIndex: number): Promise<void> {
  if (keyIndex < 0 || keyIndex > 8) return;
  const jpegBase64 = getBlankTileJpegBase64();
  if (!jpegBase64) return;
  await invoke<boolean>("set_key_image", { keyIndex, jpegBase64 });
}
