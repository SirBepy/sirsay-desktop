const HALF =
  "M0,-3C3,-9 12,-10 16,-3C19,2 23,2 26,-4C28,6 20,11 13,10C7,9.5 2,6 0,2Z";

/** One-colour mustache bubble, in the text colour. */
const HandyHand = ({
  width,
  height,
  className,
}: {
  width?: number | string;
  height?: number | string;
  className?: string;
}) => (
  <svg
    width={width || 126}
    height={height || 135}
    viewBox="25 27 58 58"
    fill="currentColor"
    className={className}
    xmlns="http://www.w3.org/2000/svg"
  >
    <mask
      id="sirsay-stache"
      maskUnits="userSpaceOnUse"
      x="0"
      y="0"
      width="108"
      height="108"
    >
      <rect width="108" height="108" fill="#fff" />
      <path transform="translate(54 51) scale(0.95)" fill="#000" d={HALF} />
      <path
        transform="translate(54 51) scale(-0.95 0.95)"
        fill="#000"
        d={HALF}
      />
    </mask>
    <path
      mask="url(#sirsay-stache)"
      d="M42,31H66A15,15 0,0 1,81 46V56A15,15 0,0 1,66 71H53L39,81L41,70A15,15 0,0 1,27 56V46A15,15 0,0 1,42 31Z"
    />
  </svg>
);

export default HandyHand;
