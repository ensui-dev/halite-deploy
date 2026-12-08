"use client";

import { Button, ConfirmDialog } from "@halite/ui";
import { useRouter } from "next/navigation";
import { useId, useState, useTransition, type ReactNode } from "react";
import { confirmCode, type ActionResult } from "@/lib/actions";
import { majorAcknowledgement } from "@/lib/jobs";
import styles from "./action-dialog.module.css";

type Props = {
  /** The button that opens it, with an ellipsis: "Deploy…", "Roll back to v1.4.1…". */
  trigger: string;
  triggerVariant?: "primary" | "secondary" | "quiet";
  /**
   * Why it can't be done now (pattern 5): the trigger is disabled with this reason. With `node`,
   * the reason is shown as that (with a link, say) and `text` is what the button is described by.
   */
  unavailable?: string | { text: string; node: ReactNode } | undefined;
  title: string;
  confirmLabel: string;
  pendingLabel: string;
  variant?: "primary" | "danger";
  acknowledgement?: string | undefined;
  /** For a deploy: the version, so a major-version answer from the server can ask for the acknowledgement. */
  version?: string | undefined;
  children: ReactNode;
  /** The Server Action, bound to its target: gets the idempotency key and the acknowledgement. */
  run: (key: string, acknowledged: boolean) => Promise<ActionResult>;
};

/**
 * A sensitive action behind its confirmation (pattern 2). When the API asks, "Confirm it's you"
 * appears inline; once confirmed the action is sent again with the same key, so it never runs
 * twice. On success the job page opens (pattern 6).
 */
export function ActionDialog({ trigger, triggerVariant = "secondary", unavailable, run, children, version, acknowledgement, ...dialog }: Props) {
  const [ack, setAck] = useState(acknowledgement);
  const [open, setOpen] = useState(false);
  const [key, setKey] = useState("");
  const [error, setError] = useState<string>();
  const [reauth, setReauth] = useState<"code" | "halite-id">();
  const [ackNeeded, setAckNeeded] = useState(false);
  const [code, setCode] = useState("");
  const [pending, start] = useTransition();
  const [acknowledged, setAcknowledged] = useState(false);
  const router = useRouter();
  const reasonId = useId();

  const openDialog = () => {
    setKey(crypto.randomUUID());
    setError(undefined);
    setReauth(undefined);
    setAckNeeded(false);
    setCode("");
    setAcknowledged(false);
    setAck(acknowledgement);
    setOpen(true);
  };

  const doSend = async () => {
    setError(undefined);
    const r = await run(key, acknowledged);
    if (r.ok) {
      setOpen(false);
      // The job page is this app's: open it without a page load. Otherwise show the change here.
      if (r.jobId !== undefined) router.push(`/jobs/${r.jobId}`);
      else router.refresh();
      return;
    }
    if (r.code === "reauthentication_required") {
      setReauth("code");
      return;
    }
    if (r.code === "major_confirmation_required") {
      setAck((a) => a ?? (version ? majorAcknowledgement(version) : "I've checked this version's release notes and the review is done."));
      setAckNeeded(true);
    }
    setError(r.detail);
  };
  const send = () => start(doSend);

  const confirm = () =>
    start(async () => {
      const r = await confirmCode(code);
      if (r.ok) {
        setReauth(undefined);
        setCode("");
        await doSend();
        return;
      }
      if (r.code === "confirm_with_halite_id") setReauth("halite-id");
      else setError(r.detail);
    });

  const here = typeof window === "undefined" ? "/" : window.location.pathname;
  return (
    <>
      {typeof unavailable === "object" ? (
        <span className={styles.withReason}>
          <Button variant={triggerVariant} onPress={openDialog} disabledReason={unavailable.text} disabledReasonId={reasonId}>
            {trigger}
          </Button>
          <span id={reasonId} className={`${styles.reason} detail`}>
            {unavailable.node}
          </span>
        </span>
      ) : (
        <Button variant={triggerVariant} onPress={openDialog} {...(unavailable ? { disabledReason: unavailable } : {})}>
          {trigger}
        </Button>
      )}
      <ConfirmDialog
        isOpen={open}
        onOpenChange={setOpen}
        pending={pending}
        onConfirm={send}
        acknowledgementNeeded={ackNeeded}
        {...(error ? { error } : {})}
        {...dialog}
        {...(ack ? { acknowledgement: ack, onAcknowledge: setAcknowledged } : {})}
        {...(reauth
          ? {
              reauth:
                reauth === "code" ? (
                  <form
                    className={styles.reauth}
                    onSubmit={(e) => {
                      e.preventDefault();
                      confirm();
                    }}
                  >
                    <p className="label">Confirm it&apos;s you</p>
                    <label className={styles.field}>
                      <span className="detail">The 6-digit code from your authenticator app</span>
                      <input
                        className={styles.input}
                        name="code"
                        inputMode="numeric"
                        autoComplete="one-time-code"
                        value={code}
                        onChange={(e) => setCode(e.target.value)}
                        disabled={pending}
                      />
                    </label>
                    <Button type="submit" variant="secondary" pending={pending} pendingLabel="Confirming…">
                      Confirm
                    </Button>
                  </form>
                ) : (
                  <p className="body">
                    Your account signs in with Halite ID.{" "}
                    <a href={`/auth/again?next=${encodeURIComponent(here)}`}>Confirm it&apos;s you with Halite ID</a>, then try
                    again.
                  </p>
                ),
            }
          : {})}
      >
        {children}
      </ConfirmDialog>
    </>
  );
}

