const win = document.getElementById('win'), root = document.documentElement
const q = new URLSearchParams(location.hash.slice(1))
function go(id) {
  document.querySelectorAll('.view').forEach(v => v.classList.toggle('show', v.id === id))
  document.querySelectorAll('.ctl [data-go]').forEach(b => b.setAttribute('aria-pressed', String(b.dataset.go === id)))
  document.querySelectorAll('.memo p').forEach(p => p.classList.toggle('show', p.dataset.memo === id))
}
document.addEventListener('click', e => {
  const b = e.target.closest('button'); if (!b) return
  if (b.dataset.go) go(b.dataset.go)
  if ('theme' in b.dataset) root.classList.toggle('light')
  if ('panel' in b.dataset) win.classList.toggle('nopanel')
  if ('solid' in b.dataset) root.classList.toggle('solid')
  if (b.classList.contains('sw')) b.setAttribute('aria-checked', String(b.getAttribute('aria-checked') !== 'true'))
})
if (q.get('theme') === 'light') root.classList.add('light')
if (q.has('tall')) root.classList.add('tall')
if (q.has('solid')) root.classList.add('solid')
go(q.get('page') || 'chat')
