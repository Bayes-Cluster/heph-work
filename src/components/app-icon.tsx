import Image from "next/image"

export function AppIcon({ className }: { className?: string }) {
  return (
    <Image
      src="/icon.svg"
      alt="Heph Work"
      width={128}
      height={128}
      className={className}
    />
  )
}
