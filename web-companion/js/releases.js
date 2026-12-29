import { FALLBACK_RELEASE, GITHUB_REPO } from "./config.js";

function findAsset(assets, ext) {
  return (assets || []).find((a) => (a.name || "").toLowerCase().endsWith(ext));
}

function formatBytes(bytes) {
  if (!Number.isFinite(bytes) || bytes <= 0) return "";
  return `${(bytes / (1024 * 1024)).toFixed(1)} MB`;
}

export async function loadLatestRelease() {
  if (!GITHUB_REPO || GITHUB_REPO.includes("YOUR_GITHUB_USERNAME")) {
    return { source: "static-config", release: FALLBACK_RELEASE };
  }

  const apiUrl = `https://api.github.com/repos/${GITHUB_REPO}/releases/latest`;
  try {
    const res = await fetch(apiUrl, {
      headers: { Accept: "application/vnd.github+json" },
    });
    if (!res.ok) {
      return { source: `fallback (${res.status})`, release: FALLBACK_RELEASE };
    }
    const data = await res.json();
    const assets = data.assets || [];
    const exe = findAsset(assets, ".exe");
    const zip = findAsset(assets, ".zip");
    const checksumAsset = assets.find((a) => (a.name || "").toLowerCase().includes("sha256"));

    const notes = (data.body || "")
      .split(/\r?\n/)
      .map((l) => l.replace(/^[-*]\s*/, "").trim())
      .filter(Boolean)
      .slice(0, 6);

    return {
      source: "github-api",
      release: {
        tagName: data.tag_name || FALLBACK_RELEASE.tagName,
        publishedAt: (data.published_at || "").slice(0, 10) || FALLBACK_RELEASE.publishedAt,
        releaseUrl: data.html_url || FALLBACK_RELEASE.releaseUrl,
        changelog: notes.length ? notes : FALLBACK_RELEASE.changelog,
        installer: {
          name: exe?.name || FALLBACK_RELEASE.installer.name,
          url: exe?.browser_download_url || data.html_url || FALLBACK_RELEASE.installer.url,
          sizeLabel: exe ? formatBytes(exe.size) : FALLBACK_RELEASE.installer.sizeLabel,
          sha256: exe?.digest || (checksumAsset ? `See ${checksumAsset.name}` : FALLBACK_RELEASE.installer.sha256),
        },
        portable: {
          name: zip?.name || FALLBACK_RELEASE.portable.name,
          url: zip?.browser_download_url || data.html_url || FALLBACK_RELEASE.portable.url,
          sizeLabel: zip ? formatBytes(zip.size) : FALLBACK_RELEASE.portable.sizeLabel,
          sha256: zip?.digest || (checksumAsset ? `See ${checksumAsset.name}` : FALLBACK_RELEASE.portable.sha256),
        },
      },
    };
  } catch {
    return { source: "offline-fallback", release: FALLBACK_RELEASE };
  }
}
