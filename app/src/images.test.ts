import { afterEach, describe, expect, it, vi } from "vitest";
import { MAX_IMAGES, imageFiles, prepareImage } from "./images";

const file = (name: string, type: string, size = 10) => new File([new Uint8Array(size)], name, { type });

describe("imageFiles", () => {
  it("is empty for nothing", () => {
    expect(imageFiles(null)).toEqual([]);
    expect(imageFiles(undefined)).toEqual([]);
  });

  it("keeps only images from a file list", () => {
    const png = file("a.png", "image/png");
    const txt = file("a.txt", "text/plain");
    expect(imageFiles([png, txt] as unknown as FileList)).toEqual([png]);
  });

  it("drops the TIFF copy macOS adds to a copied screenshot", () => {
    const png = file("shot.png", "image/png");
    const tiff = file("shot.tiff", "image/tiff");
    expect(imageFiles([png, tiff] as unknown as FileList)).toEqual([png]);
    // A TIFF on its own is still the person's image.
    expect(imageFiles([tiff] as unknown as FileList)).toEqual([tiff]);
  });

  it("reads clipboard items, skipping strings", () => {
    const png = file("p.png", "image/png");
    const items = [
      { kind: "string", getAsFile: () => null },
      { kind: "file", getAsFile: () => png },
    ];
    expect(imageFiles(items as unknown as DataTransferItemList)).toEqual([png]);
  });

  it("caps a message at a handful of images", () => {
    expect(MAX_IMAGES).toBeGreaterThan(0);
  });
});

describe("prepareImage", () => {
  const RealImage = globalThis.Image;
  afterEach(() => {
    globalThis.Image = RealImage;
  });

  /** jsdom decodes no images; this one "loads" at a given size, or fails. */
  function fakeImage(width: number, height: number, fail = false) {
    globalThis.Image = class {
      naturalWidth = width;
      naturalHeight = height;
      onload: (() => void) | null = null;
      onerror: (() => void) | null = null;
      set src(_: string) {
        queueMicrotask(() => (fail ? this.onerror?.() : this.onload?.()));
      }
    } as unknown as typeof Image;
  }

  it("refuses what isn't an image", async () => {
    await expect(prepareImage(file("notes.txt", "text/plain"), "notes.txt")).rejects.toThrow("notes.txt isn't an image");
  });

  it("sends a small image as it is", async () => {
    fakeImage(800, 600);
    const image = await prepareImage(file("s.png", "image/png"), "s.png");
    expect(image.media_type).toBe("image/png");
    expect(image.name).toBe("s.png");
    expect(image.preview.startsWith("data:image/png;base64,")).toBe(true);
    expect(image.preview.endsWith(image.data)).toBe(true);
  });

  it("explains an image the webview can't decode", async () => {
    fakeImage(0, 0, true);
    await expect(prepareImage(file("x.png", "image/png"))).rejects.toThrow(/couldn't read that image/);
  });

  it("scales a large one down to the long edge the model uses", async () => {
    fakeImage(3200, 1600);
    const drawImage = vi.fn();
    const getContext = vi.spyOn(HTMLCanvasElement.prototype, "getContext").mockReturnValue({ drawImage } as never);
    const toDataURL = vi.spyOn(HTMLCanvasElement.prototype, "toDataURL").mockReturnValue("data:image/png;base64,AAAA");
    const image = await prepareImage(file("big.png", "image/png"), "big.png");
    expect(drawImage).toHaveBeenCalledWith(expect.anything(), 0, 0, 1600, 800);
    expect(image).toMatchObject({ media_type: "image/png", data: "AAAA" });
    getContext.mockRestore();
    toDataURL.mockRestore();
  });
});
