"use client";

import { Button, ConfirmDialog, StatusGlyph } from "@halite/ui";
import { useRouter } from "next/navigation";
import { useEffect, useId, useRef, useState, useTransition, type ReactNode } from "react";
import { TextLink } from "@/components/app-link";
import { confirmCode, rollBack, rollbackTarget, type ActionResult } from "@/lib/actions";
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
  /** For a rollback: the project, so a changed target (`rollback_target_changed`) can be refetched and offered. */
  rollbackOf?: string | undefined;
  /** For a rollback: the version that can be deployed again afterwards, for the re-asked body. */
  rollbackAfter?: string | null | undefined;
  /** The project the action is on: after a `conflict`, the confirm button is off naming it (C-4). */
  project?: string | undefined;
  children: ReactNode;
  /** The Server Action, bound to its target: gets the idempotency key and the acknowledgement. */
  run: (key: string, acknowledged: boolean) => Promise<ActionResult>;
};

/** What a confirmation keeps while the person confirms in Halite ID (C-8), in sessionStorage. */
type Resume = { dialog: string; acknowledged: boolean };
const RESUME = "#resume-";
const stored = (key: string) => `halite-deploy-resume-${key}`;

/** The confirmation's primary button: what "Confirm it's you" moves focus to when there's no field. */
function confirmButton(from: HTMLElement | null): HTMLElement | null {
  const dialog = from?.closest<HTMLElement>('[role="dialog"], [role="alertdialog"]');
  const buttons = dialog?.querySelectorAll<HTMLElement>("button");
  return buttons?.[buttons.length - 1] ?? null;
}

/** Moves focus to the confirm button once it shows (the Halite ID path has no field to focus). */
function FocusConfirm() {
  const ref = useRef<HTMLSpanElement>(null);
  useEffect(() => confirmButton(ref.current)?.focus(), []);
  return <span ref={ref} hidden />;
}

/**
 * A sensitive action behind its confirmation (pattern 2). When the API asks, "Confirm it's you"
 * appears inline, and the one primary button keeps its label: pressing it (or Enter in the code
 * field) confirms the code, then sends the action with the same key, so it never runs twice. An
 * account that signs in with Halite ID confirms there and comes back to this confirmation. On
 * success the job page opens (pattern 6).
 */
export function ActionDialog({ trigger, triggerVariant = "secondary", unavailable, run, children, version, acknowledgement, rollbackOf, rollbackAfter, project, ...dialog }: Props) {
  const [ack, setAck] = useState(acknowledgement);
  const [open, setOpen] = useState(false);
  const [key, setKey] = useState("");
  const [error, setError] = useState<ReactNode>();
  const [reauth, setReauth] = useState<"code" | "halite-id">();
  const [ackNeeded, setAckNeeded] = useState(false);
  const [code, setCode] = useState("");
  const [codeError, setCodeError] = useState<string>();
  const [phase, setPhase] = useState<"confirming" | "sending">("sending");
  const [pending, start] = useTransition();
  const [acknowledged, setAcknowledged] = useState(false);
  const [retarget, setRetarget] = useState<{ title: string; confirmLabel: string; target: string }>();
  // The job holding the project after a `conflict`: sending again can't work until it ends.
  const [busyWith, setBusyWith] = useState<number>();
  const router = useRouter();
  const reasonId = useId();
  const codeId = useId();
  const codeErrorId = useId();
  const codeRef = useRef<HTMLInputElement>(null);

  const reset = (newKey: string) => {
    setKey(newKey);
    setError(undefined);
    setReauth(undefined);
    setAckNeeded(false);
    setCode("");
    setCodeError(undefined);
    setAcknowledged(false);
    setAck(acknowledgement);
    setRetarget(undefined);
    setBusyWith(undefined);
  };
  const openDialog = () => {
    reset(crypto.randomUUID());
    setOpen(true);
  };

  // Back from Halite ID (C-8): reopen this confirmation with its key and acknowledgement, the
  // primary focused. Nothing is sent until the person presses it.
  useEffect(() => {
    const hash = window.location.hash;
    if (!hash.startsWith(RESUME)) return;
    const resumeKey = hash.slice(RESUME.length);
    let saved: Resume | null;
    try {
      saved = JSON.parse(sessionStorage.getItem(stored(resumeKey)) ?? "null") as Resume | null;
    } catch {
      saved = null;
    }
    if (saved?.dialog !== dialog.title) return;
    sessionStorage.removeItem(stored(resumeKey));
    window.history.replaceState(window.history.state, "", window.location.pathname + window.location.search);
    reset(/^[0-9a-f-]{36}$/.test(resumeKey) ? resumeKey : crypto.randomUUID());
    setOpen(true);
    const ticked = saved.acknowledged;
    // Once the dialog has opened (and done its own focus and reset): tick the box again, then
    // focus the primary. Polled, because the dialog mounts a little later.
    let waited = 0;
    const restore = () => {
      const dialogEl = document.querySelector<HTMLElement>('[role="dialog"], [role="alertdialog"]');
      if (!dialogEl) {
        waited += 50;
        if (waited < 3_000) setTimeout(restore, 50);
        return;
      }
      const box = dialogEl.querySelector<HTMLInputElement>('input[type="checkbox"]');
      if (ticked && box && !box.checked) box.click();
      confirmButton(dialogEl.querySelector("button"))?.focus();
    };
    setTimeout(restore, 100);
    // Runs once, on arrival.
  }, []);

  const send = async (useKey = key, act = run) => {
    setError(undefined);
    setPhase("sending");
    const r = await act(useKey, acknowledged);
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
    if (r.code === "rollback_target_changed" && rollbackOf) {
      const target = await rollbackTarget(rollbackOf);
      if (target) {
        // Asked again with the new target and a new key: the refused request stays refused.
        setRetarget({ title: `The version before the live one is now ${target}. Roll back to ${target}?`, confirmLabel: `Roll back to ${target}`, target });
        setKey(crypto.randomUUID());
        return;
      }
    }
    if (r.code === "conflict" && r.jobId !== undefined) {
      setBusyWith(r.jobId);
      setError(
        <>
          {r.detail} <TextLink href={`/jobs/${r.jobId}`}>See job {r.jobId}</TextLink>
        </>,
      );
      return;
    }
    setError(r.detail);
  };

  const confirmThenSend = () =>
    start(async () => {
      setCodeError(undefined);
      setPhase("confirming");
      const r = await confirmCode(code);
      if (r.ok) {
        setReauth(undefined);
        setCode("");
        await send();
        return;
      }
      if (r.code === "confirm_with_halite_id") {
        setReauth("halite-id");
        return;
      }
      if (r.code === "validation") {
        // Under the field, with the typed code selected so it can be typed over (pattern 4).
        setCodeError(r.detail);
        setTimeout(() => codeRef.current?.select(), 0);
        return;
      }
      setError(r.detail);
    });

  const goToHaliteId = () => {
    const saved: Resume = { dialog: dialog.title, acknowledged };
    try {
      sessionStorage.setItem(stored(key), JSON.stringify(saved));
    } catch {
      // Storage refused: the confirmation opens fresh on return, which is harmless.
    }
    const back = `${window.location.pathname}${window.location.search}${RESUME}${key}`;
    window.location.assign(`/auth/again?next=${encodeURIComponent(back)}`);
  };

  const onConfirm = () => {
    if (reauth === "halite-id") return goToHaliteId();
    if (reauth === "code") return confirmThenSend();
    const target = retarget?.target;
    start(() => (target && rollbackOf ? send(key, (k) => rollBack(rollbackOf, target, k)) : send()));
  };

  const confirmLabel = reauth === "halite-id" ? "Confirm with Halite ID" : (retarget?.confirmLabel ?? dialog.confirmLabel);
  const pendingLabel = phase === "confirming" ? "Confirming…" : retarget ? "Rolling back…" : dialog.pendingLabel;
  const busyProject = project ?? rollbackOf;
  const busyReason = busyWith === undefined ? undefined : `${busyProject ?? "The project"} is busy with job ${busyWith}.`;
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
        onConfirm={onConfirm}
        acknowledgementNeeded={ackNeeded}
        {...(error ? { error } : {})}
        {...dialog}
        title={retarget?.title ?? dialog.title}
        confirmLabel={confirmLabel}
        pendingLabel={pendingLabel}
        {...(busyReason ? { disabledReason: busyReason } : {})}
        {...(ack ? { acknowledgement: ack, onAcknowledge: setAcknowledged } : {})}
        {...(reauth
          ? {
              reauth:
                reauth === "code" ? (
                  <form
                    className={styles.reauth}
                    onSubmit={(e) => {
                      e.preventDefault();
                      if (!pending) confirmThenSend();
                    }}
                  >
                    <p className="label">Confirm it&apos;s you</p>
                    <label className={styles.field} htmlFor={codeId}>
                      <span className="detail">The 6-digit code from your authenticator app</span>
                    </label>
                    <input
                      ref={codeRef}
                      id={codeId}
                      className={styles.input}
                      name="code"
                      inputMode="numeric"
                      autoComplete="one-time-code"
                      value={code}
                      onChange={(e) => setCode(e.target.value)}
                      readOnly={pending}
                      aria-invalid={codeError ? true : undefined}
                      {...(codeError ? { "aria-describedby": codeErrorId } : {})}
                    />
                    {codeError ? (
                      <p id={codeErrorId} className={`${styles.codeError} detail`}>
                        <StatusGlyph kind="failed" />
                        {codeError}
                      </p>
                    ) : null}
                  </form>
                ) : (
                  <div className={styles.reauth}>
                    <p className="label">Confirm it&apos;s you</p>
                    <p className="body">
                      Your account signs in with Halite ID, so you confirm it&apos;s you there. You come back to this confirmation afterwards.
                    </p>
                    <FocusConfirm />
                  </div>
                ),
            }
          : {})}
      >
        {retarget && rollbackOf ? (
          // Asked again: the body names the new target, as the title does (C-4).
          <p>
            The server restarts {rollbackOf} with {retarget.target}.{rollbackAfter ? ` You can deploy ${rollbackAfter} again afterwards.` : ""}
          </p>
        ) : (
          children
        )}
      </ConfirmDialog>
    </>
  );
}
