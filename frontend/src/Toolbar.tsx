import { isSort, SORTS, type Sort } from './api'

type Props = {
  search: string
  smart: boolean
  sort: Sort
  onSearch: (search: string) => void
  onToggleSmart: () => void
  onSort: (sort: Sort) => void
}

export function Toolbar({ search, smart, sort, onSearch, onToggleSmart, onSort }: Props) {
  const ranked = smart && search.trim() !== ''

  return (
    <div className="toolbar">
      <input
        type="search"
        className="search"
        placeholder={smart ? "Describe what's in the image" : 'Search filenames and tags'}
        aria-label="Search images"
        value={search}
        onChange={(e) => onSearch(e.target.value)}
      />
      <button
        type="button"
        className="smart"
        aria-pressed={smart}
        title="Search by what images look like instead of their filenames and tags"
        onClick={onToggleSmart}
      >
        Smart
      </button>
      <select
        className="sort"
        aria-label="Sort images"
        title={ranked ? 'Smart search shows the best matches first' : undefined}
        disabled={ranked}
        value={sort}
        onChange={(e) => isSort(e.target.value) && onSort(e.target.value)}
      >
        {Object.entries(SORTS).map(([value, label]) => (
          <option key={value} value={value}>
            {label}
          </option>
        ))}
      </select>
    </div>
  )
}
