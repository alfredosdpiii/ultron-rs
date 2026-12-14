import { useEffect, useState } from "react";
import { getCachedAssetUrl, loadAssetDataUrl } from "../api/tauri";

export function useAssetUrl(assetPath: string | null | undefined): string | null {
  const [url, setUrl] = useState<string | null>(() => getCachedAssetUrl(assetPath ?? null));

  useEffect(() => {
    if (!assetPath) {
      setUrl(null);
      return;
    }
    const cached = getCachedAssetUrl(assetPath);
    if (cached) {
      setUrl(cached);
      return;
    }
    let cancelled = false;
    void loadAssetDataUrl(assetPath).then((resolved) => {
      if (!cancelled) {
        setUrl(resolved);
      }
    });
    return () => {
      cancelled = true;
    };
  }, [assetPath]);

  return url;
}
