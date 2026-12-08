"use client";

import { useRouter } from "next/navigation";
import { createContext, useContext, useTransition, type ReactNode } from "react";

type Pending = { pending: boolean; replace: (url: string) => void };

const Context = createContext<Pending | null>(null);

/**
 * Shares one transition between a list's filters and the list (pattern 8b; H-8): while the new
 * list loads, the old rows stay, dimmed and `aria-busy`, and the filters stay usable.
 */
export function PendingProvider({ children }: { children: ReactNode }) {
  const router = useRouter();
  const [pending, start] = useTransition();
  const replace = (url: string) => start(() => router.replace(url, { scroll: false }));
  return <Context.Provider value={{ pending, replace }}>{children}</Context.Provider>;
}

export function usePending(): Pending {
  const value = useContext(Context);
  if (!value) throw new Error("usePending needs a PendingProvider");
  return value;
}

/** The list's wrapper: dimmed and busy while a filter change loads. */
export function Busy({ className, busyClassName, children }: { className?: string; busyClassName: string; children: ReactNode }) {
  const { pending } = usePending();
  return (
    <div className={[className, pending ? busyClassName : ""].filter(Boolean).join(" ") || undefined} aria-busy={pending}>
      {children}
    </div>
  );
}
