import * as React from "react"
import { cn } from "cn"
import { Slider as SliderPrimitive } from "radix-ui"

function Slider({
  className,
  defaultValue,
  value,
  min = 0,
  max = 100,
  thumbLabel,
  thumbValueText,
  trackClassName,
  ...props
}: React.ComponentProps<typeof SliderPrimitive.Root> & {
  /** Accessible name for the thumb(s). */
  thumbLabel?: string
  /** Human-readable value, e.g. "80%". */
  thumbValueText?: string
  /** Extra classes for the track, e.g. a gradient for a scale that is not an amount. */
  trackClassName?: string
}) {
  const _values = React.useMemo(
    () =>
      Array.isArray(value)
        ? value
        : Array.isArray(defaultValue)
          ? defaultValue
          : [min, max],
    [value, defaultValue, min, max]
  )

  return (
    <SliderPrimitive.Root
      data-slot="slider"
      defaultValue={defaultValue}
      value={value}
      min={min}
      max={max}
      className={cn(
        "group/slider relative flex min-h-12 w-full touch-none items-center select-none data-disabled:opacity-50 data-vertical:h-full data-vertical:min-h-40 data-vertical:w-12 data-vertical:flex-col",
        className
      )}
      {...props}
    >
      {/* A thick, filled track: how much is as readable as a bar chart. */}
      <SliderPrimitive.Track
        data-slot="slider-track"
        className={cn(
          "relative grow overflow-hidden rounded-xl bg-muted data-horizontal:h-12 data-horizontal:w-full data-vertical:h-full data-vertical:w-12",
          trackClassName
        )}
      >
        <SliderPrimitive.Range
          data-slot="slider-range"
          className="absolute bg-primary transition-opacity select-none data-horizontal:h-full data-vertical:w-full"
        />
      </SliderPrimitive.Track>
      {Array.from({ length: _values.length }, (_, index) => (
        <SliderPrimitive.Thumb
          data-slot="slider-thumb"
          key={index}
          aria-label={thumbLabel}
          aria-valuetext={thumbValueText}
          className="relative block h-10 w-7 shrink-0 rounded-lg bg-background shadow-md ring-1 ring-foreground/10 transition-transform duration-150 ease-[cubic-bezier(0.3,1.4,0.6,1)] select-none group-data-vertical/slider:h-7 group-data-vertical/slider:w-10 before:absolute before:top-1/2 before:left-1/2 before:h-4 before:w-0.5 before:-translate-x-1/2 before:-translate-y-1/2 before:rounded-full before:bg-foreground/30 group-data-vertical/slider:before:h-0.5 group-data-vertical/slider:before:w-4 after:absolute after:-inset-3 focus-visible:ring-3 focus-visible:ring-ring focus-visible:outline-hidden active:scale-105 motion-reduce:transition-none disabled:pointer-events-none dark:bg-foreground dark:before:bg-background/40"
        />
      ))}
    </SliderPrimitive.Root>
  )
}

export { Slider }
