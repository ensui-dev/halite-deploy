import "@halite/tokens/css/deploy.css";
import "@halite/tokens/css/type.css";
import "@halite/ui/base.css";
import { ThemeScript } from "@halite/chrome";
import type { Metadata } from "next";
import type { ReactNode } from "react";
import appleIcon from "@/assets/marks/deploy-apple-touch-icon.png";
import icon16 from "@/assets/marks/deploy-favicon-16.png";
import icon32 from "@/assets/marks/deploy-favicon-32.png";
import iconSvg from "@/assets/marks/deploy-favicon.svg";

/**
 * The favicon set (D25, design web/proposals/marks/working/web/): the SVG, light or dark by the
 * system's choice (a tab can't see the theme menu), with 32 and 16 px PNGs as fallbacks and the
 * 180 px Apple touch icon. Imported, so they're served under /_next/static, which the tunnel
 * sends to this app; /icon.svg and /apple-icon.png would go to the Rust app.
 */
export const metadata: Metadata = {
  title: { default: "Halite Deploy", template: "%s · Halite Deploy" },
  robots: { index: false, follow: false },
  icons: {
    icon: [
      { url: (iconSvg as { src: string }).src, type: "image/svg+xml" },
      { url: icon32.src, sizes: "32x32", type: "image/png" },
      { url: icon16.src, sizes: "16x16", type: "image/png" },
    ],
    apple: [{ url: appleIcon.src, sizes: "180x180" }],
  },
};

export default function RootLayout({ children }: { children: ReactNode }) {
  return (
    <html lang="en">
      <head>
        <ThemeScript />
      </head>
      <body>{children}</body>
    </html>
  );
}
