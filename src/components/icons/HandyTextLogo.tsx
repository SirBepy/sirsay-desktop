/* eslint-disable i18next/no-literal-string -- the product name */
/** The SirSay wordmark: mark plus name. */
const HandyTextLogo = ({
  width,
  height,
  className,
}: {
  width?: number;
  height?: number;
  className?: string;
}) => {
  return (
    <svg
      width={width}
      height={height}
      className={className}
      viewBox="0 0 250 69"
      xmlns="http://www.w3.org/2000/svg"
      role="img"
      aria-label="SirSay"
    >
      <g transform="translate(-19.5 -19.5)">
        <rect x="19.5" y="19.5" width="69" height="69" rx="15" fill="#4F46E5" />
        <path
          fill="#fff"
          d="M42,31H66A15,15 0,0 1,81 46V56A15,15 0,0 1,66 71H53L39,81L41,70A15,15 0,0 1,27 56V46A15,15 0,0 1,42 31Z"
        />
        <path
          transform="translate(54 51) scale(0.97)"
          fill="#A5B4FC"
          d="M0,-3C3,-9 12,-10 16,-3C19,2 23,2 26,-4C28,6 20,11 13,10C7,9.5 2,6 0,2Z"
        />
        <path
          transform="translate(54 51) scale(-0.97 0.97)"
          fill="#A5B4FC"
          d="M0,-3C3,-9 12,-10 16,-3C19,2 23,2 26,-4C28,6 20,11 13,10C7,9.5 2,6 0,2Z"
        />
        <path
          d="M51.62,48.18V53.35M56.38,48.18V53.35M47.35,45.33V57.62M60.65,45.33V57.62M42.89,45.80V59.05M65.11,45.80V59.05M38.80,50.08V58.10M69.20,50.08V58.10M34.53,53.88V56.67M73.47,53.88V56.67M30.25,49.60V52.40M77.75,49.60V52.40"
          stroke="#312E81"
          strokeWidth="2.9"
          strokeLinecap="round"
        />
      </g>
      <text
        x="80"
        y="50"
        textLength="168"
        lengthAdjust="spacingAndGlyphs"
        className="fill-text font-display"
        fontSize="46"
        fontWeight="700"
      >
        SirSay
      </text>
    </svg>
  );
};

export default HandyTextLogo;
