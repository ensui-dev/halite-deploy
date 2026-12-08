import styles from "./deploy-mark.module.css";

/**
 * Halite Deploy's mark (D25, D27): the working mark's small drawing, the salt cube's hexagon with
 * the up arrow cut out, 24 × 24 px. Inlined from the design's
 * `web/proposals/marks/working/web/deploy-mark.svg` (path data as it is there) so its one colour,
 * `--halite-mark-ink`, follows the theme menu. Hidden from screen readers: the home link already
 * says "Halite Deploy".
 */
export function DeployMark() {
  return (
    <svg className={styles.mark} viewBox="27 27 54 54" width="24" height="24" aria-hidden="true" focusable="false">
      <path
        className={styles.ink}
        fillRule="evenodd"
        d="M54.000 28.200L76.343 41.100L76.343 66.900L54.000 79.800L31.657 66.900L31.657 41.100ZM54.000 41.000L66.480 54.000H59.200V67.000H48.800V54.000H41.520Z"
      />
    </svg>
  );
}
