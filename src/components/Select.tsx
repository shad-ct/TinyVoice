import { useEffect, useId, useRef, useState } from "react";
import { Check, ChevronDown } from "lucide-react";

export interface SelectOption {
  value: string;
  label: string;
  description?: string;
}

interface SelectProps {
  value: string;
  options: SelectOption[];
  onChange: (value: string) => void;
  placeholder?: string;
  label?: string;
  className?: string;
  menuClassName?: string;
  disabled?: boolean;
}

/**
 * App-styled dropdown that replaces native <select> so the UI keeps its
 * dark visual language on every platform (including Windows WebView2).
 */
export default function Select({
  value,
  options,
  onChange,
  placeholder = "Select…",
  label,
  className = "",
  menuClassName = "",
  disabled = false,
}: SelectProps) {
  const [open, setOpen] = useState(false);
  const [highlighted, setHighlighted] = useState(0);
  const rootRef = useRef<HTMLDivElement>(null);
  const listboxId = useId();
  const selectedIndex = options.findIndex((option) => option.value === value);
  const selected = selectedIndex >= 0 ? options[selectedIndex] : undefined;

  useEffect(() => {
    if (!open) return;
    const onPointerDown = (event: MouseEvent) => {
      if (!rootRef.current?.contains(event.target as Node)) setOpen(false);
    };
    document.addEventListener("mousedown", onPointerDown);
    return () => document.removeEventListener("mousedown", onPointerDown);
  }, [open]);

  useEffect(() => {
    if (disabled && open) setOpen(false);
  }, [disabled, open]);

  const openMenu = () => {
    if (disabled) return;
    setHighlighted(selectedIndex >= 0 ? selectedIndex : 0);
    setOpen(true);
  };

  const choose = (option: SelectOption) => {
    onChange(option.value);
    setOpen(false);
  };

  const move = (delta: number) => {
    if (options.length === 0) return;
    setHighlighted((index) => (index + delta + options.length) % options.length);
  };

  return (
    <div ref={rootRef} className={`relative inline-block text-left ${className}`}>
      <button
        type="button"
        disabled={disabled}
        aria-label={label}
        aria-haspopup="listbox"
        aria-expanded={open}
        aria-controls={open ? listboxId : undefined}
        onClick={() => (open ? setOpen(false) : openMenu())}
        onKeyDown={(event) => {
          if (event.key === "ArrowDown") {
            event.preventDefault();
            if (!open) openMenu();
            else move(1);
          } else if (event.key === "ArrowUp") {
            event.preventDefault();
            if (!open) openMenu();
            else move(-1);
          } else if (event.key === "Enter" || event.key === " ") {
            event.preventDefault();
            if (!open) {
              openMenu();
            } else if (options[highlighted]) {
              choose(options[highlighted]);
            }
          } else if (event.key === "Escape" && open) {
            event.preventDefault();
            setOpen(false);
          } else if (event.key === "Tab") {
            setOpen(false);
          }
        }}
        className={`inline-flex w-full items-center justify-between gap-2 rounded-lg border border-zinc-700/80 bg-[#0b0c0e] px-2.5 py-1.5 text-xs text-zinc-100 outline-none transition hover:border-zinc-500 focus:border-zinc-500 disabled:cursor-not-allowed disabled:opacity-50 ${open ? "border-zinc-500" : ""}`}
      >
        <span className={`truncate ${selected ? "" : "text-zinc-500"}`}>
          {selected?.label ?? placeholder}
        </span>
        <ChevronDown
          className={`h-3.5 w-3.5 shrink-0 text-zinc-400 transition-transform ${open ? "rotate-180" : ""}`}
        />
      </button>

      {open && (
        <div
          id={listboxId}
          role="listbox"
          aria-label={label}
          className={`absolute right-0 z-50 mt-1 max-h-72 w-max min-w-full max-w-[340px] overflow-y-auto rounded-xl border border-zinc-700/90 bg-[#121318] p-1 shadow-2xl shadow-black/60 ${menuClassName}`}
        >
          {options.length === 0 ? (
            <div className="px-2.5 py-2 text-xs text-zinc-500">
              No options available
            </div>
          ) : (
            options.map((option, index) => {
              const isSelected = option.value === value;
              const isHighlighted = index === highlighted;
              return (
                <button
                  key={option.value}
                  type="button"
                  role="option"
                  aria-selected={isSelected}
                  onMouseEnter={() => setHighlighted(index)}
                  onClick={() => choose(option)}
                  className={`flex w-full items-center justify-between gap-4 rounded-lg px-2.5 py-1.5 text-left text-xs transition ${
                    isHighlighted
                      ? "bg-zinc-800 text-white"
                      : isSelected
                        ? "bg-zinc-800/60 text-zinc-100"
                        : "text-zinc-300"
                  }`}
                >
                  <span className="min-w-0">
                    <span className="block truncate font-medium">
                      {option.label}
                    </span>
                    {option.description && (
                      <span className="mt-0.5 block truncate text-[10px] text-zinc-500">
                        {option.description}
                      </span>
                    )}
                  </span>
                  {isSelected && (
                    <Check className="h-3.5 w-3.5 shrink-0 text-emerald-400" />
                  )}
                </button>
              );
            })
          )}
        </div>
      )}
    </div>
  );
}
