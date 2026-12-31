import { useState } from 'react'
import type { Image } from './api'

type Props = {
  image: Image
  current: boolean
}

// Shows the thumbnail at full size until the original has loaded
export function LightboxImage({ image, current }: Props) {
  const [loaded, setLoaded] = useState(false)
  const { width, height } = image

  return (
    <img
      src={image.url}
      alt={current ? (image.original_filename ?? '') : ''}
      aria-hidden={!current}
      style={{
        aspectRatio: `${width} / ${height}`,
        width: `min(${width}px, 100cqw, ${(100 * width) / height}cqh)`,
        backgroundImage: loaded ? undefined : `url("${image.thumbnail_url}")`,
      }}
      onLoad={() => setLoaded(true)}
      onClick={(e) => e.stopPropagation()}
    />
  )
}
