import type { NextConfig } from "next";

// Security headers every answer carries. The Content-Security-Policy is set per request in
// proxy.ts, because signed-in pages carry a fresh nonce (the plan's C.11, option B).
const headers = [
  { key: "X-Content-Type-Options", value: "nosniff" },
  { key: "Referrer-Policy", value: "same-origin" },
  { key: "Cross-Origin-Opener-Policy", value: "same-origin" },
  { key: "Cross-Origin-Resource-Policy", value: "same-origin" },
  { key: "Permissions-Policy", value: "camera=(), microphone=(), geolocation=(), payment=(), usb=()" },
];

const config: NextConfig = {
  cacheComponents: true,
  partialPrefetching: true,
  output: "standalone",
  poweredByHeader: false,
  reactStrictMode: true,
  // Script files carry integrity hashes; the CSP allows only the app's own origin for them.
  experimental: { sri: { algorithm: "sha256" } },
  // The shared packages ship TypeScript source.
  transpilePackages: ["@halite/chrome", "@halite/config", "@halite/icons", "@halite/session", "@halite/ui"],
  images: { unoptimized: true },
  async headers() {
    return [{ source: "/:path*", headers }];
  },
};

export default config;
