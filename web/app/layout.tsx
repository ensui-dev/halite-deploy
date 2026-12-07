import "@halite/tokens/css/deploy.css";
import "@halite/tokens/css/type.css";
import "@halite/ui/base.css";
import { ThemeScript } from "@halite/chrome";
import type { Metadata } from "next";
import type { ReactNode } from "react";

export const metadata: Metadata = {
  title: { default: "Halite Deploy", template: "%s · Halite Deploy" },
  robots: { index: false, follow: false },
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
