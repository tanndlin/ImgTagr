import { useEffect, useState } from 'react'
import { type Image, listSimilar } from './api'
import { message } from './message'

const LIMIT = 8
// Long enough that flipping through images doesn't fetch for each one
const DELAY_MS = 200

type Result = { id: string; images: Image[]; error?: string }

type Props = {
  image: Image
  onOpen: (images: Image[], index: number) => void
}

export function SimilarImages({ image, onOpen }: Props) {
  const [result, setResult] = useState<Result>()
  const { id } = image

  useEffect(() => {
    let stale = false

    async function load() {
      let loaded: Result
      try {
        loaded = { id, images: await listSimilar(id, LIMIT) }
      } catch (err) {
        loaded = { id, images: [], error: message(err) }
      }

      if (!stale) {
        setResult(loaded)
      }
    }

    const timer = setTimeout(load, DELAY_MS)
    return () => {
      stale = true
      clearTimeout(timer)
    }
  }, [id])

  if (result?.id !== id) {
    return null
  }

  return (
    <div
      className="lightbox-similar"
      role="group"
      aria-label="Similar images"
      onClick={(e) => e.stopPropagation()}
      onTouchStart={(e) => e.stopPropagation()}
    >
      {result.error && <p>Similar images: {result.error}</p>}
      {result.images.map((similar, i) => (
        <button
          key={similar.id}
          type="button"
          title={similar.original_filename ?? undefined}
          aria-label={`View similar image ${similar.original_filename ?? i + 1}`}
          onClick={() => onOpen([image, ...result.images], i + 1)}
        >
          <img src={similar.thumbnail_url} alt="" />
        </button>
      ))}
    </div>
  )
}
