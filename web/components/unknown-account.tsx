import { AccountSlot } from "@halite/chrome";
import { UserCircleIcon } from "@halite/icons";
import styles from "./unknown-account.module.css";

/**
 * The account slot when the account didn't load (the design review's R-2): it keeps its place
 * with a neutral avatar, the person glyph, and its menu still has Your account and Sign out.
 * `AccountSlot` draws initials only, so the glyph sits over its empty avatar.
 */
export function UnknownAccount({ onSignOut }: { onSignOut: () => Promise<void> }) {
  return (
    <span className={styles.slot}>
      <AccountSlot name="" role="Your account didn't load" accountHref="/account" onSignOut={onSignOut} />
      <span className={styles.glyph} aria-hidden="true">
        <UserCircleIcon />
      </span>
    </span>
  );
}
