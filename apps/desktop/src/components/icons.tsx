import type { ReactNode, SVGProps } from "react";

// Hand-drawn inline SVGs: the workbench intentionally uses no icon package,
// emoji or external assets. Every icon inherits `currentColor`.

export type IconProps = SVGProps<SVGSVGElement>;

function StrokeIcon({ children, ...props }: IconProps & { children: ReactNode }) {
  return (
    <svg
      viewBox="0 0 24 24"
      width="1em"
      height="1em"
      fill="none"
      stroke="currentColor"
      strokeWidth={1.65}
      strokeLinecap="round"
      strokeLinejoin="round"
      aria-hidden="true"
      focusable="false"
      {...props}
    >
      {children}
    </svg>
  );
}

/** Isometric cube mark, tinted only with the workbench accent token. */
export function BrandMark(props: IconProps) {
  return (
    <svg
      viewBox="0 0 24 24"
      width="1em"
      height="1em"
      aria-hidden="true"
      focusable="false"
      {...props}
    >
      <path d="M12 2.4 20.8 7.2v9.6L12 21.6 3.2 16.8V7.2L12 2.4Z" fill="var(--accent)" fillOpacity=".24" />
      <path d="M12 3.5 19.5 7.8 12 12.2 4.5 7.8 12 3.5Z" fill="var(--accent)" fillOpacity=".96" />
      <path d="M4.5 7.8 12 12.2v7.9l-7.5-3.85V7.8Z" fill="var(--accent)" fillOpacity=".68" />
      <path d="M19.5 7.8v8.45L12 20.1v-7.9l7.5-4.4Z" fill="var(--accent)" fillOpacity=".42" />
    </svg>
  );
}

export function PlusIcon(props: IconProps) {
  return (
    <StrokeIcon {...props}>
      <path d="M12 5.5v13M5.5 12h13" />
    </StrokeIcon>
  );
}

export function CloseIcon(props: IconProps) {
  return (
    <StrokeIcon {...props}>
      <path d="m6.5 6.5 11 11M17.5 6.5l-11 11" />
    </StrokeIcon>
  );
}

export function CheckIcon(props: IconProps) {
  return (
    <StrokeIcon {...props}>
      <path d="m5 12.6 4.5 4.5L19 6.9" />
    </StrokeIcon>
  );
}

export function ChevronRightIcon(props: IconProps) {
  return (
    <StrokeIcon {...props}>
      <path d="m9.5 6 6 6-6 6" />
    </StrokeIcon>
  );
}

export function ChevronDownIcon(props: IconProps) {
  return (
    <StrokeIcon {...props}>
      <path d="m6 9.5 6 6 6-6" />
    </StrokeIcon>
  );
}

export function FolderIcon(props: IconProps) {
  return (
    <StrokeIcon {...props}>
      <path d="M3.2 6.9c0-1 .8-1.8 1.8-1.8h4.1l2 2.2H19c1 0 1.8.8 1.8 1.8v8c0 1-.8 1.8-1.8 1.8H5c-1 0-1.8-.8-1.8-1.8V6.9Z" />
    </StrokeIcon>
  );
}

export function FolderPlusIcon(props: IconProps) {
  return (
    <StrokeIcon {...props}>
      <path d="M3.2 6.9c0-1 .8-1.8 1.8-1.8h4.1l2 2.2H19c1 0 1.8.8 1.8 1.8v8c0 1-.8 1.8-1.8 1.8H5c-1 0-1.8-.8-1.8-1.8V6.9Z" />
      <path d="M12 10.6v5.2M9.4 13.2h5.2" />
    </StrokeIcon>
  );
}

/** Generic document without a dedicated editor (unknown/plain files in the tree). */
export function FileIcon(props: IconProps) {
  return (
    <StrokeIcon {...props}>
      <path d="M6.4 3.4h7.2l4 4v13.2H6.4V3.4Z" />
      <path d="M13.6 3.6v4h4" />
    </StrokeIcon>
  );
}

export function CubeIcon(props: IconProps) {
  return (
    <StrokeIcon {...props}>
      <path d="M12 3.2 20 7.6v8.8L12 20.8 4 16.4V7.6L12 3.2Z" />
      <path d="M4 7.6 12 12l8-4.4M12 12v8.8" />
    </StrokeIcon>
  );
}

export function AssemblyIcon(props: IconProps) {
  return (
    <StrokeIcon {...props}>
      <path d="M12 3.4 4 7.6l8 4.2 8-4.2-8-4.2Z" />
      <path d="m4 12 8 4.2 8-4.2M4 16.3l8 4.2 8-4.2" />
    </StrokeIcon>
  );
}

export function DrawingIcon(props: IconProps) {
  return (
    <StrokeIcon {...props}>
      <rect x="4" y="3.6" width="16" height="16.8" rx="1.8" />
      <path d="M7.6 16.2V9.4l4.4 4.2 4.4-4.2v6.8" />
    </StrokeIcon>
  );
}

export function PackageIcon(props: IconProps) {
  return (
    <StrokeIcon {...props}>
      <rect x="3.4" y="7.2" width="17.2" height="12.4" rx="1.6" />
      <path d="M3.6 11.2h16.8M9.4 7.4V4.6h5.2v2.8M12 7.4v3.8" />
    </StrokeIcon>
  );
}

export function SparkleIcon(props: IconProps) {
  return (
    <StrokeIcon {...props}>
      <path d="M10.5 3.5 12 7.7l4.2 1.5-4.2 1.5-1.5 4.2-1.5-4.2L4.8 9.2 9 7.7l1.5-4.2Z" />
      <path d="M17.8 14.2l.75 2.05 2.05.75-2.05.75-.75 2.05-.75-2.05-2.05-.75 2.05-.75.75-2.05Z" />
    </StrokeIcon>
  );
}

export function TemplateIcon(props: IconProps) {
  return (
    <StrokeIcon {...props}>
      <rect x="3.5" y="4.5" width="17" height="15" rx="2" />
      <path d="M3.5 9.5h17M9.5 9.5v10" />
    </StrokeIcon>
  );
}

export function PluginIcon(props: IconProps) {
  return (
    <StrokeIcon {...props}>
      <rect x="4" y="4" width="7" height="7" rx="1.4" />
      <rect x="13" y="4" width="7" height="7" rx="1.4" />
      <rect x="4" y="13" width="7" height="7" rx="1.4" />
      <path d="M16.5 13v7M13 16.5h7" />
    </StrokeIcon>
  );
}

export function SettingsIcon(props: IconProps) {
  return (
    <StrokeIcon {...props}>
      <circle cx="12" cy="12" r="3.1" />
      <path d="M19.4 15a1.7 1.7 0 0 0 .34 1.87l.06.06a2 2 0 1 1-2.83 2.83l-.06-.06a1.7 1.7 0 0 0-1.87-.34 1.7 1.7 0 0 0-1.03 1.56V21a2 2 0 1 1-4 0v-.09a1.7 1.7 0 0 0-1.1-1.56 1.7 1.7 0 0 0-1.87.34l-.06.06a2 2 0 1 1-2.83-2.83l.06-.06a1.7 1.7 0 0 0 .34-1.87 1.7 1.7 0 0 0-1.56-1.03H3a2 2 0 1 1 0-4h.09A1.7 1.7 0 0 0 4.65 9.1a1.7 1.7 0 0 0-.34-1.87l-.06-.06a2 2 0 1 1 2.83-2.83l.06.06a1.7 1.7 0 0 0 1.87.34h.08A1.7 1.7 0 0 0 10.1 3.2V3a2 2 0 1 1 4 0v.09a1.7 1.7 0 0 0 1.03 1.56 1.7 1.7 0 0 0 1.87-.34l.06-.06a2 2 0 1 1 2.83 2.83l-.06.06a1.7 1.7 0 0 0-.34 1.87v.08c.22.62.8 1.03 1.56 1.03H21a2 2 0 1 1 0 4h-.09a1.7 1.7 0 0 0-1.51 1.03Z" />
    </StrokeIcon>
  );
}

export function SearchIcon(props: IconProps) {
  return (
    <StrokeIcon {...props}>
      <circle cx="11" cy="11" r="6.4" />
      <path d="m16 16 4.3 4.3" />
    </StrokeIcon>
  );
}

export function InfoIcon(props: IconProps) {
  return (
    <StrokeIcon {...props}>
      <circle cx="12" cy="12" r="8.6" />
      <path d="M12 11v5.2M12 7.9h.01" />
    </StrokeIcon>
  );
}

export function PaletteIcon(props: IconProps) {
  return (
    <StrokeIcon {...props}>
      <path d="M12 3.2a8.8 8.8 0 1 0 0 17.6c1.3 0 2.2-.9 2.2-2 0-.5-.2-.9-.5-1.3-.3-.4-.4-.8-.4-1.2 0-1 .8-1.8 1.8-1.8h1.8a3.9 3.9 0 0 0 3.9-3.9c0-4.1-4-7.4-8.8-7.4Z" />
      <circle cx="7.6" cy="11.4" r=".95" fill="currentColor" stroke="none" />
      <circle cx="9.8" cy="7.7" r=".95" fill="currentColor" stroke="none" />
      <circle cx="14.2" cy="7.5" r=".95" fill="currentColor" stroke="none" />
      <circle cx="17" cy="10.6" r=".95" fill="currentColor" stroke="none" />
    </StrokeIcon>
  );
}

export function LayoutIcon(props: IconProps) {
  return (
    <StrokeIcon {...props}>
      <rect x="3.2" y="4.2" width="17.6" height="15.6" rx="2" />
      <path d="M3.4 9h17.2M9.2 9v10.4" />
    </StrokeIcon>
  );
}

export function PropertiesIcon(props: IconProps) {
  return (
    <StrokeIcon {...props}>
      <path d="M4 6.6h8.2M17.3 6.6h2.7M4 12h2.4M11.5 12h8.5M4 17.4h7.1M16.4 17.4h3.6" />
      <circle cx="14.8" cy="6.6" r="2.1" />
      <circle cx="8.9" cy="12" r="2.1" />
      <circle cx="13.8" cy="17.4" r="2.1" />
    </StrokeIcon>
  );
}

export function GridIcon(props: IconProps) {
  return (
    <StrokeIcon {...props}>
      <rect x="3.5" y="3.5" width="17" height="17" rx="1.6" />
      <path d="M3.5 9.2h17M3.5 14.8h17M9.2 3.5v17M14.8 3.5v17" />
    </StrokeIcon>
  );
}

export function AxesIcon(props: IconProps) {
  return (
    <StrokeIcon {...props}>
      <path d="M12 12V4.6M12 12h7.4M12 12l-5.4 5.4" />
      <circle cx="12" cy="3.5" r="1.1" />
      <circle cx="20.5" cy="12" r="1.1" />
      <circle cx="5.6" cy="18.4" r="1.1" />
    </StrokeIcon>
  );
}

export function RotateIcon(props: IconProps) {
  return (
    <StrokeIcon {...props}>
      <path d="M20 12a8 8 0 1 1-2.35-5.65" />
      <path d="M20 4.5v4.3h-4.3" />
    </StrokeIcon>
  );
}

export function EyeIcon(props: IconProps) {
  return (
    <StrokeIcon {...props}>
      <path d="M2.8 12s3.4-6.2 9.2-6.2 9.2 6.2 9.2 6.2-3.4 6.2-9.2 6.2S2.8 12 2.8 12Z" />
      <circle cx="12" cy="12" r="2.8" />
    </StrokeIcon>
  );
}

export function EyeOffIcon(props: IconProps) {
  return (
    <StrokeIcon {...props}>
      <path d="M4.2 4.2 19.8 19.8" />
      <path d="M9.7 6.2c.7-.2 1.5-.4 2.3-.4 5.8 0 9.2 6.2 9.2 6.2a16 16 0 0 1-2.5 3.2M6.4 7.7A16.5 16.5 0 0 0 2.8 12s3.4 6.2 9.2 6.2c1.1 0 2.1-.2 3-.6" />
      <path d="M10.1 10.1a2.8 2.8 0 0 0 3.8 3.8" />
    </StrokeIcon>
  );
}

export function FitViewIcon(props: IconProps) {
  return (
    <StrokeIcon {...props}>
      <path d="M4 9V4h5M15 4h5v5M20 15v5h-5M9 20H4v-5" />
      <rect x="9" y="9" width="6" height="6" rx="1" />
    </StrokeIcon>
  );
}

export function FocusSelectedIcon(props: IconProps) {
  return (
    <StrokeIcon {...props}>
      <circle cx="12" cy="12" r="3.8" />
      <path d="M12 3v4M12 17v4M3 12h4M17 12h4" />
      <circle cx="12" cy="12" r="1.1" fill="currentColor" stroke="none" />
    </StrokeIcon>
  );
}

export function IsoViewIcon(props: IconProps) {
  return (
    <StrokeIcon {...props}>
      <path d="M12 3.2 20 7.6v8.8L12 20.8 4 16.4V7.6L12 3.2Z" />
      <path d="M4 7.6 12 12l8-4.4M12 12v8.8" />
    </StrokeIcon>
  );
}

export function TopViewIcon(props: IconProps) {
  return (
    <StrokeIcon {...props}>
      <path d="M12 3.2 20 7.6v8.8L12 20.8 4 16.4V7.6L12 3.2Z" />
      <path
        d="M4 7.6 12 12l8-4.4L12 3.2 4 7.6Z"
        fill="currentColor"
        fillOpacity=".28"
      />
      <path d="M12 12v8.8" />
    </StrokeIcon>
  );
}

export function BottomViewIcon(props: IconProps) {
  return (
    <StrokeIcon {...props}>
      <path d="M12 3.2 20 7.6v8.8L12 20.8 4 16.4V7.6L12 3.2Z" />
      <path d="M4 7.6 12 12l8-4.4" />
      <path
        d="M4 16.4 12 12l8 4.4-8 4.4-8-4.4Z"
        fill="currentColor"
        fillOpacity=".28"
      />
    </StrokeIcon>
  );
}

export function PanelLeftIcon(props: IconProps) {
  return (
    <StrokeIcon {...props}>
      <rect x="3.2" y="4.2" width="17.6" height="15.6" rx="2" />
      <path d="M9 4.4v15.2" />
    </StrokeIcon>
  );
}

export function PanelRightIcon(props: IconProps) {
  return (
    <StrokeIcon {...props}>
      <rect x="3.2" y="4.2" width="17.6" height="15.6" rx="2" />
      <path d="M15 4.4v15.2" />
    </StrokeIcon>
  );
}

/** UG-style coincident faces: two opposed plates joining on a shared plane. */
export function FaceCoincidentIcon(props: IconProps) {
  return (
    <StrokeIcon {...props}>
      <path d="M4.2 5.4v13.2h4.4V5.4H4.2Z" />
      <path d="M15.4 5.4v13.2h4.4V5.4h-4.4Z" />
      <path d="M8.6 12h6.8" strokeDasharray="2 2" />
    </StrokeIcon>
  );
}

/** UG-style concentric axes: two circles sharing a centre line. */
export function CoaxialIcon(props: IconProps) {
  return (
    <StrokeIcon {...props}>
      <circle cx="12" cy="12" r="7.6" />
      <circle cx="12" cy="12" r="3.2" />
      <path d="M12 2.2v4.2M12 17.6v4.2M2.2 12h4.2M17.6 12h4.2" />
    </StrokeIcon>
  );
}

/** UG-style point coincidence: two frames meeting at one point. */
export function PointCoincidentIcon(props: IconProps) {
  return (
    <StrokeIcon {...props}>
      <path d="M4 6.5h6v6H4zM14 11.5h6v6h-6z" />
      <path d="M12 9.2v5.6M9.2 12h5.6" />
      <circle cx="12" cy="12" r="1.5" />
    </StrokeIcon>
  );
}

export function RefreshIcon(props: IconProps) {
  return (
    <StrokeIcon {...props}>
      <path d="M20 11a8 8 0 0 0-13.5-4.6L4 9M4 4.5V9h4.5" />
      <path d="M4 13a8 8 0 0 0 13.5 4.6L20 15M20 19.5V15h-4.5" />
    </StrokeIcon>
  );
}

export function AlertIcon(props: IconProps) {
  return (
    <StrokeIcon {...props}>
      <path d="M12 4.6 21 19.4H3L12 4.6Z" />
      <path d="M12 10.2v4.2M12 17.1h.01" />
    </StrokeIcon>
  );
}

export function LockIcon(props: IconProps) {
  return (
    <StrokeIcon {...props}>
      <rect x="5" y="10.5" width="14" height="9.5" rx="2" />
      <path d="M8.2 10.5V8a3.8 3.8 0 0 1 7.6 0v2.5M12 14.5v2" />
    </StrokeIcon>
  );
}

export function ArrowUpIcon(props: IconProps) {
  return (
    <StrokeIcon {...props}>
      <path d="M12 19V5.5M6.2 11.2 12 5.5l5.8 5.7" />
    </StrokeIcon>
  );
}

export function TrashIcon(props: IconProps) {
  return (
    <StrokeIcon {...props}>
      <path d="M4.5 7h15M9.5 7V4.8h5V7M6.5 7l.8 12.2h9.4L17.5 7M10 10.6v5.4M14 10.6v5.4" />
    </StrokeIcon>
  );
}

export function PlugIcon(props: IconProps) {
  return (
    <StrokeIcon {...props}>
      <path d="M9 3.5v4M15 3.5v4M6.5 7.5h11v3.2a5.5 5.5 0 0 1-11 0V7.5ZM12 16.2v4.3" />
    </StrokeIcon>
  );
}
