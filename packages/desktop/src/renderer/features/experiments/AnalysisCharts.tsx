import type { RunSeries, StatisticGroup } from '@researchos/shared'
import { useT } from '../../i18n'

type Point = RunSeries['points'][number]
export type ChartMode = 'errorBars' | 'scatter' | 'heat' | 'curve'
export interface Curve extends RunSeries { label: string; file: string; runId: string; x: string; y: string }
export const palette = ['#1565b2', '#c34d15', '#207953', '#8540b5', '#b33369', '#38587c']

/** Screen buckets retain both extrema and their original order, never bridging restarts. */
export function reducePoints(data: Point[], bins = 640): Point[] {
  if (data.length <= bins * 2) return data
  const output: Point[] = []
  const step = Math.ceil(data.length / bins)
  for (let i = 0; i < data.length;) {
    const first = i
    let min = i, max = i
    while (i < data.length && i < first + step && data[i]![2] === data[first]![2]) {
      if (data[i]![1] < data[min]![1]) min = i
      if (data[i]![1] > data[max]![1]) max = i
      i++
    }
    for (const index of [...new Set([first,min,max,i-1])].sort((a,b) => a-b)) output.push(data[index]!)
  }
  return output
}

const fmt = (n: number) => String(Number(n.toPrecision(5)))
export function AnalysisCharts({ groups, mode, xKey, yKey, curves, label, focus }: {
  groups: StatisticGroup[]
  mode: ChartMode
  xKey: string
  yKey: string
  curves: Curve[]
  label: string
  focus: (index: number) => void
}) {
  const t = useT()
  const heat = mode === 'heat'
  const scatter = mode === 'scatter'
  const line = mode === 'curve'
  const xs = [...new Set(groups.map(g => g.params[xKey] ?? '—'))]
  const ys = [...new Set(groups.map(g => g.params[yKey] ?? '—'))]
  const rows = groups.flatMap((g,i) => {
    const x = scatter ? Number(g.params[xKey] || NaN) : heat ? xs.indexOf(g.params[xKey] ?? '—') : i
    if (!Number.isFinite(x)) return []
    return [{ i, x, y: heat ? ys.indexOf(g.params[yKey] ?? '—') : g.mean, error: heat || scatter ? 0 : (g.sd ?? 0), group: g }]
  })
  if (heat && (!xKey || !yKey || xKey === yKey || new Set(rows.map(r => r.x + ':' + r.y)).size !== rows.length)) {
    return <p>{t('analysis.heatHint')}</p>
  }
  let xmin = Infinity, xmax = -Infinity, ymin = Infinity, ymax = -Infinity
  const include = (x: number, y: number) => {
    xmin = Math.min(xmin, x); xmax = Math.max(xmax, x); ymin = Math.min(ymin, y); ymax = Math.max(ymax, y)
  }
  if (line) {
    for (const series of curves) for (const [x,y] of series.points) include(x,y)
  } else for (const row of rows) { include(row.x, row.y-row.error); include(row.x,row.y+row.error) }
  if (!Number.isFinite(xmin)) return <p>{t('analysis.noPoints')}</p>
  if (xmin === xmax || heat) { xmin -= 0.5; xmax += 0.5 }
  if (ymin === ymax || heat) { ymin -= 0.5; ymax += 0.5 }
  const xPos = (x: number) => 90 + 620*(x-xmin)/(xmax-xmin)
  const yPos = (y: number) => 294 - 240*(y-ymin)/(ymax-ymin)
  const min = Math.min(...groups.map(g => g.mean)), max = Math.max(...groups.map(g => g.mean))
  const title = line ? (curves[0]?.y ?? '') : label
  const xLabel = line ? curves[0]?.x : scatter || heat ? xKey : t('analysis.group')
  return <svg xmlns="http://www.w3.org/2000/svg" width="760" height={365 + (line ? curves.length * 19 : 0)}
      viewBox={'0 0 760 ' + (365 + (line ? curves.length * 19 : 0))}
      style={{ width: '100%', height: 'auto' }} role="img" aria-label={title} fontFamily="sans-serif" fontSize="12" fill="#344963">
    <rect width="100%" height="100%" fill="#fff" rx="8"/>
    <text x="24" y="26" fontSize="14" fontWeight="600">{title.slice(0,76)} {mode === 'errorBars' && '± 1 SD'} {heat && '· ' + yKey}</text>
    {Array.from({ length: heat ? ys.length : 5 }, (_, i) => {
      const y = heat ? i : ymin + i*(ymax-ymin)/4
      return <g key={i}><text x="80" y={yPos(y)+4} textAnchor="end">{heat ? ys[i]?.slice(0,10) : fmt(y)}</text>
        <line x1="90" x2="710" y1={yPos(y)} y2={yPos(y)} stroke="#dce5ef"/></g>
    })}
    {(line || scatter ? [0,1,2,3,4].map(i => xmin + i*(xmax-xmin)/4) : heat ? xs.map((_,i) => i) : rows.map(r => r.x))
      .map((x,i,all) => i % Math.ceil(all.length/12) === 0 && <text key={i} x={xPos(x)} y="315" textAnchor="middle">
        {line || scatter ? fmt(x) : heat ? xs[i]?.slice(0,9) : i+1}</text>)}
    <text x="400" y="342" textAnchor="middle">{xLabel}</text>
    {line ? curves.map((c,i) => {
      const color = palette[i%palette.length]
      const data = reducePoints(c.points)
      return <g key={i}>
        <path stroke={color} fill="none" strokeWidth="2" strokeDasharray={['none','7 3','2 3'][i%3]}
          d={data.map(([x,y,p], j) => (j === 0 || p !== data[j-1]?.[2] ? 'M' : 'L') + xPos(x).toFixed(2)+' '+yPos(y).toFixed(2)).join(' ')}/>
        <text x="90" y={360+i*19} fill={color}>{c.label.slice(0,58)} · n={c.points.length}</text></g>
    }) : rows.map(({ i,x,y,error,group }) => {
      const cx = xPos(x), cy = yPos(y), top = yPos(y+error), bottom = yPos(y-error)
      const w = 620 / xs.length, h = 240 / ys.length
      const name = (i+1) + ' · ' + fmt(group.mean) + ' (n=' + group.n + ')'
      return <g key={group.id} tabIndex={0} role="button" aria-label={name} onClick={() => focus(i)}
          onKeyDown={e => { if (e.key === 'Enter' || e.key === ' ') focus(i) }} style={{ cursor: 'pointer' }}>
        <title>{name}</title>
        {heat ? <>
          <rect x={cx-w/2+1} y={cy-h/2+1} width={Math.max(1,w-2)} height={Math.max(1,h-2)} fill="#3489ce"
            fillOpacity={0.15+0.55*(group.mean-min)/(max-min || 1)}/>
          {w > 54 && h > 17 && <text x={cx} y={cy+4} textAnchor="middle">{fmt(group.mean)}</text>}
        </> : <>
          {error > 0 && <path d={'M'+cx+' '+top+'V'+bottom+'m-5 0h10M'+(cx-5)+' '+top+'h10'} stroke="#235c8c" strokeWidth="2"/>}
          <circle cx={cx} cy={cy} r="5" fill="#1565b2" stroke="white"/>
        </>}
      </g>
    })}
  </svg>
}
