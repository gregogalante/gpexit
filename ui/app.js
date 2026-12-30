const $ = id => document.getElementById(id)
const native = window.__TAURI__.core
let state = { configured: false, task: { running: false } }
let picked = []
let pending = []
let archiveTask = null
let gallerySize = 0
let confirming = null
let cancelling = false
let currentView = 'settings'
let galleryView = 'browse'
let busy = false
let polling = false
let page = 1
let pages = 1
let browsePage = 1
let browsePages = 1
let trashPage = 1
let trashPages = 1
let browseLoaded = false
let galleryOptionsLoaded = false
let trashLoaded = false
const titles = {
  archive: [t('Archive'), t('Add new photos and keep one ZIP file per year.')],
  gallery: [t('Gallery & dates'), t('Browse your memories and choose what to keep.')],
  cleanup: [t('Assisted cleanup'), t('Choose the best of similar shots and free up space.')],
  tasks: [t('Activity'), t('Follow running operations and check the result.')],
  settings: [t('Settings'), t('Choose where your archive is.')]
}
function showError(error) {
  $('error').textContent = t(error?.message || String(error))
  $('error').hidden = false
  $('error-box').hidden = false
}
function clearError() { $('error').hidden = true; $('error-box').hidden = true }
function view(name) {
  if (!state.configured && name !== 'settings') name = 'settings'
  currentView = name
  for (const key of Object.keys(titles)) $(key).hidden = key !== name
  document.querySelectorAll('[data-view]').forEach(button => {
    const active = button.dataset.view === name
    button.classList.toggle('active', active)
    if (active) button.setAttribute('aria-current', 'page')
    else button.removeAttribute('aria-current')
  })
  $('title').textContent = titles[name][0]
  $('subtitle').textContent = titles[name][1]
  if (name === 'gallery' && state.configured && !state.task.running) run(loadActiveGallery, true)
  if (name === 'cleanup' && state.configured && !state.task.running && !cleanupLoaded) run(() => loadCleanup(cleanupPage), true)
}
async function api(path, body) {
  if (!state.configured && !['/api/state', '/api/settings'].includes(path)) {
    throw new Error(t('Choose your archive folder in Settings first.'))
  }
  const result = await native.invoke('api_request', {
    method: body === undefined ? 'GET' : 'POST', path, body: body === undefined ? null : body
  })
  if (result?.error) {
    if (body === undefined && ['/api/state', '/api/settings'].includes(path)) showError(new Error(result.error))
    else throw new Error(result.error)
  }
  return result
}
function bytes(value) {
  if (value < 1024) return `${value} B`
  if (value < 1024 ** 2) return `${(value / 1024).toFixed(1)} KB`
  if (value < 1024 ** 3) return `${(value / 1024 ** 2).toFixed(1)} MB`
  return `${(value / 1024 ** 3).toFixed(2)} GB`
}
function element(tag, className, text) {
  const node = document.createElement(tag)
  if (className) node.className = className
  if (text !== undefined) {
    node.textContent = text
    if (className?.split(' ').includes('path') || className === 'file-name') node.title = text
  }
  return node
}
function actionButton(label, operation, className = '') {
  const button = element('button', className, label)
  button.dataset.mutation = ''
  if (label === t('Move to trash')) button.title = t('The file stays on disk and can be restored from the Gallery.')
  button.addEventListener('click', () => run(operation, true))
  return button
}
function emptyState(title, description) {
  const root = element('div', 'empty')
  root.append(element('strong', '', title), element('p', '', description))
  return root
}
async function withLoading(id, operation) {
  const root = $(id)
  root.setAttribute('aria-busy', 'true')
  root.classList.toggle('is-loading', true)
  const hadContent = root.children.length > 0
  if (!hadContent) root.append(emptyState(t('Loading…'), t('Preparing files to display.')))
  try { return await operation() } catch (error) {
    const countId = { 'gallery-items': 'browse-count', conflicts: 'conflict-count' }[id]
    if (countId) $(countId).textContent = t('Loading failed. Refresh to try again.')
    if (!hadContent) root.replaceChildren(emptyState(t('Loading failed'), t('Check the error message and refresh the view to try again.')))
    throw error
  } finally {
    root.setAttribute('aria-busy', 'false')
    root.classList.toggle('is-loading', false)
  }
}
function enableTabKeyboard(selector) {
  const tabs = [...document.querySelectorAll(selector)]
  tabs.forEach((tab, index) => tab.addEventListener('keydown', event => {
    if (!['ArrowLeft', 'ArrowRight', 'Home', 'End'].includes(event.key)) return
    const direction = event.key === 'ArrowLeft' ? -1 : 1
    let target = event.key === 'Home' ? 0 : event.key === 'End' ? tabs.length - 1 : (index + direction + tabs.length) % tabs.length
    if (tabs[target].disabled) return
    event.preventDefault()
    tabs[target].focus()
    tabs[target].click()
  }))
}
function renderArchive() {
  const { volumes, previous } = state.library
  const locked = busy || state.task.running
  const created = !volumes.length
  const step = picked.length ? 'import' : pending.length ? 'update' : 'pick-archives'
  for (const id of ['pick-archives', 'import', 'update']) $(id).classList.toggle('primary', id === step)
  $('import').disabled = locked || !picked.length
  $('update').disabled = locked || !pending.length
  $('pending-summary').textContent = pending.length
    ? t('To save: {years}. Every new ZIP file is checked before it replaces the old one, which is kept.', { years: pending.map(year => t(year)).join(', ') })
    : created ? t('Your yearly ZIP files will be created here.') : t('Everything is saved. There is nothing to update.')
  const inUse = volumes.some(volume => volume.loaded)
  $('empty-gallery').disabled = locked || pending.length > 0 || !inUse
  $('empty-gallery').textContent = confirming === 'empty-gallery' ? t('Confirm: empty the gallery') : t('Empty the gallery')
  $('empty-summary').textContent = pending.length
    ? t('Available when everything is saved to your archive.')
    : inUse
      ? t('Everything is in your ZIP files. Remove the working copy to free {size}: you can open any year again.', { size: bytes(gallerySize) })
      : t('The gallery is already empty. Your photos are in the ZIP files.')
  $('password-confirmation-field').hidden = !created
  $('password-hint').textContent = created
    ? t('Choose a password to protect your new archive, or leave it empty. Keep it safe: without it the ZIP files cannot be opened.')
    : t('The one that opens your yearly ZIP files. Leave it empty if they have none. GPExit never saves it.')
  $('open-gallery').hidden = !pending.length
  $('open-all').hidden = volumes.every(volume => volume.loaded)
  $('previous-card').hidden = !previous.updates
  $('previous-summary').textContent = t('Updates: {count} · {size}', { count: previous.updates, size: bytes(previous.bytes) })
  $('discard-previous').textContent = confirming === 'discard-previous' ? t('Confirm: delete permanently') : t('Delete previous versions')
  const signature = JSON.stringify([volumes, picked])
  if ($('year-list').dataset.signature === signature) return
  $('year-list').dataset.signature = signature
  $('year-list').replaceChildren(...volumes.map(renderYear))
  if (created) $('year-list').append(emptyState(t('No yearly ZIP files yet'), t('Add your first photos above to create them.')))
  $('picked-list').hidden = !picked.length
  $('picked-list').replaceChildren(...picked.map(path => {
    const row = element('div', 'file')
    const remove = element('button', 'quiet', t('Remove'))
    remove.dataset.operation = ''
    remove.addEventListener('click', () => { picked = picked.filter(other => other !== path); setBusy() })
    const name = element('span', 'file-name', path.split(/[\\/]/).pop())
    name.title = path
    row.append(name, remove)
    return row
  }))
}
function renderYear(volume) {
  const year = volume.name.replace(/\.zip$/, '')
  const tile = element('div', volume.loaded ? 'year open' : 'year')
  const label = element('div')
  label.append(element('strong', '', t(year)), element('span', 'size', bytes(volume.size)))
  tile.append(label)
  if (volume.loaded) tile.append(element('span', 'year-state', t('In the gallery')))
  else {
    const open = actionButton(t('Open'), () => openYears([year]))
    open.setAttribute('aria-label', t('Open {name}', { name: t(year) }))
    tile.append(open)
  }
  return tile
}
async function pickArchives() {
  const files = await native.invoke('pick_archives', { title: t('Choose ZIP files') })
  picked = [...new Set([...picked, ...files])]
}
const openYears = years => task('import', { years })
// True on the second click within five seconds.
function confirmed(id) {
  if (confirming === id) {
    confirming = null
    return true
  }
  confirming = id
  setTimeout(() => {
    if (confirming === id) confirming = null
    if (state.library) renderArchive()
  }, 5000)
  return false
}
async function emptyGallery() {
  if (confirmed('empty-gallery')) await task('empty')
}
async function discardPrevious() {
  if (!confirmed('discard-previous')) return
  await api('/api/archive/discard-previous', {})
  await refresh()
  await refreshStorage()
}
function setBusy() {
  const locked = state.task.running || busy || !state.configured
  document.querySelectorAll('[data-mutation], [data-operation]').forEach(control => {
    control.disabled = locked || control.dataset.kept === 'true'
  })
  document.querySelectorAll('[data-gallery-view]').forEach(button => { button.disabled = locked })
  document.querySelectorAll('[data-view]').forEach(button => { button.disabled = busy || (!state.configured && button.dataset.view !== 'settings') })
  document.querySelectorAll('[data-settings]').forEach(button => { button.disabled = busy || state.task.running })
  $('cancel-task').disabled = !state.task.running || state.task.cancel_requested || cancelling
  $('previous').disabled = page <= 1 || locked
  $('next').disabled = page >= pages || locked
  $('browse-previous').disabled = browsePage <= 1 || locked
  $('browse-next').disabled = browsePage >= browsePages || locked
  $('trash-previous').disabled = trashPage <= 1 || locked
  $('trash-next').disabled = trashPage >= trashPages || locked
  document.querySelectorAll('[data-cleanup-mode]').forEach(button => { button.disabled = locked })
  $('cleanup-previous').disabled = cleanupPage <= 1 || locked
  $('cleanup-next').disabled = cleanupPage >= cleanupPages || locked
  updateCleanupSelection()
  if (state.library) renderArchive()
}
function renderDisk(disk) {
  const used = disk.total - disk.free
  const gpexit = Math.min(disk.gpexit, used)
  const bar = element('div', 'disk-bar')
  const legend = element('div', 'disk-legend')
  for (const [kind, label, size] of [['gpexit', 'GPExit', gpexit], ['other', t('Other files'), used - gpexit], ['free', t('Free'), disk.free]]) {
    const part = element('i', kind)
    part.style.flexGrow = size / disk.total
    bar.append(part)
    const item = element('span', kind, `${label} `)
    item.append(element('strong', '', bytes(size)))
    legend.append(item)
  }
  bar.setAttribute('aria-hidden', 'true')
  const heading = element('div', 'disk-heading')
  heading.append(element('strong', '', disk.name || t('This computer')), element('span', 'muted', t(disk.name ? 'External disk · {used} used of {total}' : '{used} used of {total}', { used: bytes(used), total: bytes(disk.total) })))
  $('disk').replaceChildren(heading, bar, legend)
}
async function refreshStorage() {
  if (!state.configured) return
  const storage = await api('/api/storage')
  const cards = []
  const labels = { archive: t('Archive'), gallery: 'Gallery', previous: t('Previous versions'), trash: t('Trash') }
  for (const [key, label] of Object.entries(labels)) {
    const stat = storage[key]
    const card = element('div', 'storage-stat')
    card.append(element('span', 'muted', label), element('strong', '', bytes(stat.bytes)), element('span', 'stats-note', t(key === 'previous' ? 'Updates: {count}' : '{count} files', { count: stat.files })))
    cards.push(card)
  }
  pending = storage.pending
  gallerySize = storage.gallery.bytes
  renderDisk(storage.disk)
  $('storage').replaceChildren(...cards)
}
async function refresh() {
  const wasRunning = state.task.running
  const wasUnavailable = Boolean(state.error)
  state = await api('/api/state')
  const reconnected = wasUnavailable && state.configured
  $('status').textContent = state.task.running ? t('Operation in progress') : t(state.task.status || 'Ready')
  $('status').dataset.running = String(state.task.running)
  $('status').dataset.error = String(state.task.status === 'Failed')
  $('archive-path').textContent = state.root || t('Not configured')
  $('archive-path').title = $('archive-path').textContent
  renderRoot()
  $('storage-overview').hidden = !state.configured
  if (!state.configured) view('settings')
  renderProgress()
  const log = Array.isArray(state.task.log) ? state.task.log.join('\n') : state.task.log
  const logText = log || t('Details will appear here when you start an operation.')
  if ($('log').textContent !== logText) $('log').textContent = logText
  setBusy()
  if (reconnected) clearError()
  if ((reconnected || wasRunning || cleanupTask) && !state.task.running && state.configured) {
    browseLoaded = false
    galleryOptionsLoaded = false
    trashLoaded = false
    cleanupLoaded = false
    if (cleanupTask) await completeCleanupTask()
    await refreshStorage()
    if (archiveTask) completeArchiveTask()
    setBusy()
    if (currentView === 'gallery') await run(loadActiveGallery, true)
    if (currentView === 'cleanup' && !cleanupLoaded) await run(() => loadCleanup(cleanupPage), true)
  }
}
function completeArchiveTask() {
  const completed = archiveTask
  archiveTask = null
  const { status, result, log } = state.task
  if (status === 'Failed') {
    view('archive')
    const message = log[log.length - 1]
    showError(new Error(message))
    if (/password/i.test(message)) setTimeout(() => $('password').focus())
  }
  if (status !== 'Completed') return
  if (completed.years) {
    view('gallery')
  } else if (completed.action === 'import') {
    picked = []
    view('archive')
    notify(result.added
      ? t('{added} new photos and videos loaded, {known} already in your archive. Review them if you like, then update the archive.', result)
      : t('No new photos: all {known} are already in your archive.', result))
  } else if (completed.action === 'empty') {
    cleanupSelection.clear()
    view('archive')
    notify(t('Gallery emptied: {size} freed. Your photos are in the yearly ZIP files.', { size: bytes(result.bytes) }))
  } else {
    $('password').value = ''
    $('password-confirmation').value = ''
    view('archive')
    notify(t('Archive updated: {updated} ZIP files rewritten, {unchanged} unchanged.', { updated: result.updated.length, unchanged: result.unchanged }))
  }
}
async function task(action, { years } = {}) {
  const body = { action }
  if (action === 'import' || action === 'export') body.password = $('password').value
  if (action === 'import') {
    if (years) body.years = years
    else body.inputs = picked
  }
  if (action === 'export' && !state.library.volumes.length) {
    body.password_confirmation = $('password-confirmation').value
    if (body.password !== body.password_confirmation) throw new Error(t('The passwords do not match.'))
  }
  await api('/api/tasks', body)
  cleanupTask = action === 'analyze' ? { kind: 'analyze' } : null
  archiveTask = action === 'analyze' ? null : { action, years }
  view('tasks')
  await refresh()
}
const previewQueue = []
let activePreviews = 0
const lazyMedia = new IntersectionObserver(entries => {
  for (const entry of entries) {
    if (!entry.isIntersecting) continue
    lazyMedia.unobserve(entry.target)
    previewQueue.push(entry.target)
  }
  drainPreviews()
}, { rootMargin: '200px' })
async function drainPreviews() {
  while (activePreviews < 3 && previewQueue.length) {
    const media = previewQueue.shift()
    if (!media.isConnected) continue
    activePreviews += 1
    native.invoke('media_source', { path: media.dataset.path })
      .then(result => {
        if (media.isConnected) media.src = native.convertFileSrc(result.path)
      })
      .catch(() => previewError(media))
      .finally(() => { activePreviews -= 1; drainPreviews() })
  }
}
function previewError(media) {
  if (!media.isConnected) return
  media.parentElement.replaceChildren(element('span', 'muted', t('No preview available for this format.')))
}
function mediaPreview(item) {
  const preview = element('div', 'preview')
  const video = item.kind === 'videos'
  const media = document.createElement(video ? 'video' : 'img')
  if (video) { media.controls = true; media.preload = 'metadata' } else { media.alt = item.path; media.loading = 'lazy' }
  media.dataset.path = item.path
  media.addEventListener('error', () => previewError(media))
  media.addEventListener(video ? 'loadedmetadata' : 'load', () => { preview.dataset.loaded = 'true' })
  preview.append(media)
  lazyMedia.observe(media)
  return preview
}
function clearPreviews(root) {
  root.querySelectorAll('img, video').forEach(media => {
    lazyMedia.unobserve(media)
    if (media.tagName === 'VIDEO') media.pause()
    media.removeAttribute('src')
  })
  root.replaceChildren()
}
function dateInfo(label, value) {
  const block = element('div', 'date-info')
  block.append(element('span', 'muted', label), element('strong', '', value || t('Not available')))
  return block
}
async function saveDate(item, date, keepGoogle = false) {
  if (!keepGoogle && !date) throw new Error(t('Choose a valid date.'))
  cleanupLoaded = false
  await api(keepGoogle ? '/api/keep' : '/api/correct', keepGoogle ? { path: item.path } : { path: item.path, date })
  browseLoaded = false
  await loadConflicts(page)
  await refreshStorage()
}
function renderConflict(item) {
  const card = element('article', 'card review')
  const details = document.createElement('div')
  const dates = element('div', 'dates')
  dates.append(dateInfo(t('Filename'), item.filename_date), dateInfo('Google · UTC', item.google_date), dateInfo('EXIF', item.exif_date), dateInfo(t('Current date'), item.current_date))
  const picker = document.createElement('input')
  picker.type = 'date'
  picker.dataset.operation = ''
  picker.setAttribute('aria-label', t('Date to set for {path}', { path: item.path }))
  picker.value = item.filename_date || ''
  const quick = element('div', 'quick')
  for (const [label, value] of [[t('Filename'), item.filename_date], ['Google', item.google_date], ['EXIF', item.exif_date], [t('Current'), item.current_date]]) {
    if (!value) continue
    quick.append(actionButton(label, async () => { picker.value = value }))
  }
  const actions = element('div', 'row')
  actions.append(actionButton(t('Set date'), () => saveDate(item, picker.value), 'primary'), actionButton(t('Confirm Google date'), () => saveDate(item, null, true)))
  details.append(element('h2', '', item.path.split('/').pop()), element('p', 'path muted', item.path), dates, picker, quick, actions)
  card.append(mediaPreview(item), details)
  return card
}
async function loadConflicts(target = 1, refresh = false) {
  return withLoading('conflicts', async () => {
    $('conflict-count').textContent = t('Scanning…')
    const result = await api('/api/conflicts?page=' + target + (refresh ? '&refresh=1' : ''))
    page = result.page
    pages = result.pages
    $('conflict-count').textContent = t('{count} files to review', { count: result.total })
    clearPreviews($('conflicts'))
    $('conflicts').append(...result.items.map(renderConflict))
    if (!result.items.length) $('conflicts').append(emptyState(t('No mismatches found'), t('Recognized filenames and available Google dates all agree.')))
    $('pager').hidden = pages <= 1
    $('page-label').textContent = `${page} / ${pages}`
  })
}
async function galleryAction(action, item) {
  await api('/api/gallery/' + action, { path: item.path })
  cleanupLoaded = false
  trashLoaded = false
  await loadGallery(browsePage)
  await refreshStorage()
}
function renderGalleryItem(item) {
  const card = element('article', 'card gallery-card')
  const actions = element('div', 'row')
  const keep = actionButton(item.kept ? t('Kept') : t('Keep'), () => galleryAction('keep', item), item.kept ? 'kept-badge' : 'primary')
  keep.dataset.kept = String(item.kept)
  keep.disabled = item.kept
  actions.append(keep, actionButton(t('Move to trash'), () => galleryAction('trash', item)))
  card.append(mediaPreview(item), element('p', 'path', item.path), element('span', 'muted', bytes(item.size)), actions)
  return card
}
async function loadGalleryOptions() {
  const options = await api('/api/gallery/options')
  for (const [id, values, placeholder] of [['year-filter', options.years, t('All years')], ['month-filter', options.months, t('All months')]]) {
    const select = $(id)
    const current = select.value
    select.replaceChildren()
    const all = element('option', '', placeholder)
    all.value = ''
    select.append(all)
    for (const value of values) {
      const option = element('option', '', value === 'Unknown year' ? t('Unknown year') : value === 'Unknown month' ? t('Unknown month') : value)
      option.value = value
      select.append(option)
    }
    select.value = values.includes(current) ? current : ''
  }
  galleryOptionsLoaded = true
}
async function loadGallery(target = 1, refresh = false) {
  return withLoading('gallery-items', async () => {
    $('browse-count').textContent = t('Loading gallery…')
    if (refresh) {
      await api('/api/gallery?page=1&refresh=1')
      galleryOptionsLoaded = false
    }
    if (!galleryOptionsLoaded) await loadGalleryOptions()
    const query = new URLSearchParams({ page: target, review: $('review-filter').value, year: $('year-filter').value, month: $('month-filter').value })
    const result = await api('/api/gallery?' + query)
    browsePage = result.page
    browsePages = result.pages
    browseLoaded = true
    $('browse-count').textContent = `${t('{count} files', { count: result.total })} · ${$('review-filter').value === 'pending' ? t('To review') : t('Whole gallery')}`
    clearPreviews($('gallery-items'))
    $('gallery-items').append(...result.items.map(renderGalleryItem))
    if (!result.items.length) $('gallery-items').append(emptyState(t('No files in this view'), $('review-filter').value === 'pending' ? t('You have reviewed every visible file. Choose All files or change year and month to continue.') : t('Try other filters or import new ZIP files into the gallery.')))
    $('browse-pager').hidden = browsePages <= 1
    $('browse-page-label').textContent = `${browsePage} / ${browsePages}`
  })
}
async function restore(item) {
  await api('/api/gallery/restore', { id: item.id })
  cleanupLoaded = false
  browseLoaded = false
  await loadTrash(trashPage)
  await refreshStorage()
}
async function loadTrash(target = 1) {
  return withLoading('trash-items', async () => {
    const result = await api('/api/trash?page=' + target)
    trashPage = result.page
    trashPages = result.pages
    trashLoaded = true
    $('trash-count').textContent = t('{count} files in the trash. They stay on disk and can be restored.', { count: result.total })
    $('trash-items').replaceChildren()
    for (const item of result.items) {
      const row = element('div', 'file trash-row')
      row.append(element('span', 'file-name path', item.path), element('span', 'size', bytes(item.size)), actionButton(t('Restore'), () => restore(item)))
      $('trash-items').append(row)
    }
    if (!result.items.length) $('trash-items').append(emptyState(t('Trash is empty'), t('Files moved here stay on disk and can be restored.')))
    $('trash-pager').hidden = trashPages <= 1
    $('trash-page-label').textContent = `${trashPage} / ${trashPages}`
  })
}
async function loadActiveGallery() {
  if (galleryView === 'browse' && !browseLoaded) await loadGallery()
  if (galleryView === 'trash' && !trashLoaded) await loadTrash()
}
function galleryTab(name) {
  galleryView = name
  for (const key of ['browse', 'dates', 'trash']) $(key + '-pane').hidden = key !== name
  document.querySelectorAll('[data-gallery-view]').forEach(button => {
    const active = button.dataset.galleryView === name
    button.classList.toggle('active', active)
    button.setAttribute('aria-selected', String(active))
    button.tabIndex = active ? 0 : -1
  })
  if (state.configured && !state.task.running) run(loadActiveGallery, true)
}
async function run(operation, exclusive = false) {
  if (exclusive && (busy || state.task.running)) return
  clearError()
  if (exclusive) { busy = true; setBusy() }
  try { await operation() } catch (error) { showError(error) } finally {
    if (exclusive) { busy = false; setBusy() }
  }
}
function renderProgress() {
  const task = state.task
  const done = Number(task.done || 0)
  const total = Number(task.total || 0)
  if (total > 0) {
    $('task-progress').max = total
    $('task-progress').value = Math.min(done, total)
    $('progress-label').textContent = `${done} / ${total}${task.cancel_requested ? t(' · Cancellation requested') : ''}`
  } else {
    $('task-progress').removeAttribute('value')
    $('progress-label').textContent = task.running ? (task.cancel_requested ? t('Cancellation requested…') : t('Operation in progress…')) : t('No task running.')
    if (!task.running) { $('task-progress').max = 1; $('task-progress').value = 0 }
  }
  $('cancel-task').textContent = task.cancel_requested ? t('Stop requested') : t('Stop task')
  $('task-status').textContent = task.running ? (task.cancel_requested ? t('Stopping…') : t('Operation in progress')) : t(task.status === 'Ready' || !task.status ? 'No task running' : task.status)
}
function renderRoot() {
  $('root').textContent = state.root || t('No folder selected')
  $('root').title = $('root').textContent
  $('choose-root').textContent = state.root ? t('Change folder') : t('Choose folder')
  $('choose-root').classList.toggle('primary', !state.configured)
}
async function chooseRoot() {
  const root = await native.invoke('pick_folder', { title: t('Select the archive folder') })
  if (!root) return
  await api('/api/settings', { root })
  picked = []
  pending = []
  $('password').value = ''
  $('password-confirmation').value = ''
  cleanupSelection.clear()
  cleanupLoaded = false
  clearPreviews($('cleanup-items'))
  $('cleanup-result').hidden = true
  browseLoaded = false
  trashLoaded = false
  galleryOptionsLoaded = false
  clearPreviews($('gallery-items'))
  clearPreviews($('conflicts'))
  $('trash-items').replaceChildren()
  await refresh()
  await refreshStorage()
  view('archive')
}
function notify(message) {
  $('notice').textContent = message
  $('notice').hidden = false
  $('notice-box').hidden = false
}
async function saveReport() {
  const result = await native.invoke('save_report', { title: t('Export date conflicts') })
  const path = typeof result === 'string' ? result : result?.path
  if (path) notify(t('CSV report saved: {path}', { path }))
}
async function cancelTask() {
  if (cancelling || !state.task.running || state.task.cancel_requested) return
  cancelling = true
  setBusy()
  try { await api('/api/cancel', {}); await refresh() } finally { cancelling = false; setBusy() }
}
async function initialize() {
  await refresh()
  if (state.configured) await refreshStorage()
  view('archive')
}
const cleanupSelection = new Map()
let cleanupMode = 'doubles'
// Visual distance and detail threshold for each choice of the suggestions filter.
const cleanupPrecision = { doubles: [5, 8, 12], similar: [3, 5, 8], quality: [20, 60, 120] }
let cleanupPage = 1
let cleanupPages = 1
let cleanupLoaded = false
let cleanupTask = null
function updateCleanupSelection() {
  const count = cleanupSelection.size
  const size = [...cleanupSelection.values()].reduce((sum, item) => sum + item.size, 0)
  $('cleanup-busy').hidden = !state.task.running
  $('cleanup-selection-hint').textContent = state.task.running
    ? t('Selection and trash are locked until the task ends. Follow progress in Activity.')
    : t('You select the files · up to 500 · approximate logical size')
  $('cleanup-selection-count').textContent = count ? t(count === 1 ? '{count} file selected · {size}' : '{count} files selected · {size}', { count, size: bytes(size) }) : t('No files selected')
  $('cleanup-clear').disabled = !count || busy || state.task.running || !state.configured
  $('cleanup-trash').disabled = !count || count > 500 || busy || state.task.running || !state.configured
}
function selectCleanupItem(item, checked) {
  if (checked && !item.fingerprint) throw new Error(t('File identity unavailable. Refresh the suggestions before selecting it.'))
  if (checked && !cleanupSelection.has(item.path) && cleanupSelection.size >= 500) {
    throw new Error(t('You can select up to 500 files per operation. Reduce the selection or finish this group first.'))
  }
  if (checked) cleanupSelection.set(item.path, { path: item.path, fingerprint: item.fingerprint, size: Number(item.size || 0) })
  else cleanupSelection.delete(item.path)
  updateCleanupSelection()
}
function syncCleanupChoices() {
  $('cleanup-items').querySelectorAll('input[data-cleanup-path]').forEach(input => { input.checked = cleanupSelection.has(input.dataset.cleanupPath) })
}
function selectOthers(group, kept) {
  const others = group.items.filter(item => item !== kept)
  const additions = others.filter(item => !cleanupSelection.has(item.path))
  const released = cleanupSelection.has(kept.path) ? 1 : 0
  if (cleanupSelection.size + additions.length - released > 500) throw new Error(t('This group exceeds the 500-file selection limit. Move the files already selected to the trash first.'))
  selectCleanupItem(kept, false)
  for (const item of others) selectCleanupItem(item, true)
  syncCleanupChoices()
}
async function keepCleanupItems(items) {
  await api('/api/cleanup/keep', { items: items.map(({ path, fingerprint }) => ({ path, fingerprint })) })
  for (const item of items) cleanupSelection.delete(item.path)
  browseLoaded = false
  await loadCleanup(cleanupPage)
}
function keepButton(label, items) {
  const button = actionButton(label, () => keepCleanupItems(items))
  button.title = t('Stays in the gallery and is not suggested again.')
  return button
}
function renderCleanupItem(item, group) {
  const card = element('article', 'card gallery-card')
  const label = element('label', 'cleanup-choice')
  const checkbox = document.createElement('input')
  checkbox.type = 'checkbox'
  checkbox.dataset.operation = ''
  checkbox.dataset.cleanupPath = item.path
  checkbox.setAttribute('aria-describedby', 'cleanup-selection-hint')
  checkbox.checked = cleanupSelection.has(item.path)
  checkbox.setAttribute('aria-label', t('Select {path}', { path: item.path }))
  checkbox.addEventListener('change', () => {
    clearError()
    try { selectCleanupItem(item, checkbox.checked) } catch (error) { checkbox.checked = false; showError(error) }
  })
  label.append(checkbox, element('span', '', t('Select for trash')))
  const actions = element('div', 'row')
  actions.append(group.items.length > 1
    ? actionButton(t('Keep only this one'), async () => selectOthers(group, item))
    : keepButton(t('Keep'), group.items))
  card.append(mediaPreview(item), element('p', 'path', item.path), element('span', 'muted', bytes(item.size)), actions, label)
  if (item.recommended) card.append(element('span', 'recommended', t('Recommended')))
  return card
}
function renderCleanupGroup(group) {
  const section = element('article', 'cleanup-group')
  const heading = element('div', 'cleanup-group-heading')
  const text = document.createElement('div')
  text.append(element('h3', '', t('{count} similar photos', { count: group.items.length })), element('p', 'muted', t('Keeping one frees {size}', { size: bytes(group.reclaimable) })))
  const actions = element('div', 'row')
  const recommended = group.items.find(item => item.recommended)
  actions.append(keepButton(t('Keep all'), group.items), actionButton(t('Keep the recommended one, select the others'), async () => selectOthers(group, recommended), 'primary'))
  heading.append(text, actions)
  const items = element('div', 'gallery-grid')
  items.append(...group.items.map(item => renderCleanupItem(item, group)))
  section.append(heading, items)
  return section
}
function renderCleanupGroups(groups) {
  if (cleanupMode === 'doubles') return groups.map(renderCleanupGroup)
  const grid = element('div', 'gallery-grid')
  grid.append(...groups.map(group => renderCleanupItem(group.items[0], group)))
  return [grid]
}
function renderCleanupSummary(summary) {
  const doubles = cleanupMode === 'doubles'
  const analysis = cleanupMode !== 'large'
  const facts = [
    [summary.groups, doubles ? t('Groups') : t('Files')],
    doubles && [bytes(summary.reclaimable), t('can be freed')],
    analysis && summary.pending && [summary.pending, t('To analyze')],
    analysis && summary.unsupported && [summary.unsupported, t('Unsupported')],
    [summary.kept_excluded, t('Already kept')]
  ]
  $('cleanup-summary').replaceChildren(...facts.filter(Boolean).map(([value, label]) => {
    const item = document.createElement('span')
    item.append(element('strong', '', String(value)), document.createTextNode(' ' + label))
    return item
  }))
  $('cleanup-analyze').classList.toggle('primary', analysis && summary.pending > 0)
}
async function loadCleanup(target = 1, refresh = false) {
  if (!state.configured) return
  const mode = cleanupMode === 'doubles' ? $('cleanup-when').value : cleanupMode
  const precision = cleanupPrecision[mode]?.[$('cleanup-precision').value]
  const query = new URLSearchParams({ mode, page: target })
  if (mode === 'large') query.set('min_bytes', Number($('cleanup-min-size').value) * 1024 * 1024)
  else query.set(mode === 'quality' ? 'quality_threshold' : 'distance', precision)
  if (mode === 'doubles') query.set('gap_seconds', 60)
  if (refresh) query.set('refresh', '1')
  $('cleanup-items').setAttribute('aria-busy', 'true')
  try {
    const result = await api('/api/cleanup?' + query)
    cleanupPage = result.page
    cleanupPages = result.pages
    cleanupLoaded = true
    renderCleanupSummary(result.summary)
    clearPreviews($('cleanup-items'))
    if (result.items.length) $('cleanup-items').append(...renderCleanupGroups(result.items))
    else {
      const requiresAnalysis = mode !== 'large' && result.summary.pending > 0
      const message = requiresAnalysis ? t('Choose Analyze photos to get suggestions. Photos are analyzed on this computer and never uploaded.') : result.summary.eligible === 0 ? t('No eligible files. Files marked Keep are left out.') : t('No suggestions with these filters.')
      $('cleanup-items').append(element('div', 'card empty', message))
    }
    $('cleanup-pager').hidden = cleanupPages <= 1
    $('cleanup-page-label').textContent = `${cleanupPage} / ${cleanupPages}`
  } finally {
    $('cleanup-items').setAttribute('aria-busy', 'false')
    setBusy()
  }
}
function cleanupTab(mode) {
  cleanupMode = mode
  cleanupLoaded = false
  $('cleanup-items').setAttribute('aria-labelledby', 'cleanup-tab-' + mode)
  $('cleanup-when-filter').hidden = mode !== 'doubles'
  $('cleanup-precision-filter').hidden = mode === 'large'
  $('cleanup-size-filter').hidden = mode !== 'large'
  document.querySelectorAll('[data-cleanup-mode]').forEach(button => {
    const active = button.dataset.cleanupMode === mode
    button.classList.toggle('active', active)
    button.setAttribute('aria-selected', String(active))
    button.tabIndex = active ? 0 : -1
  })
  run(() => loadCleanup(1), true)
}
async function cleanupTrash() {
  if (!cleanupSelection.size) throw new Error(t('Select at least one file.'))
  if (cleanupSelection.size > 500) throw new Error(t('You can move up to 500 files per operation.'))
  const items = [...cleanupSelection.values()].map(({ path, fingerprint }) => ({ path, fingerprint }))
  const result = await api('/api/cleanup/trash', { items })
  if (!result.started) throw new Error(t('The cleanup task did not start.'))
  cleanupTask = { kind: 'trash' }
  view('tasks')
  await refresh()
}
function showCleanupOutcome(result) {
  const moved = result.moved || []
  const failed = result.failed || []
  for (const item of moved) cleanupSelection.delete(item.path)
  const card = element('div', 'cleanup-outcome' + (failed.length || result.cancelled ? ' has-failures' : ''))
  card.append(element('strong', '', t(moved.length === 1 ? '{count} file moved to trash' : '{count} files moved to trash', { count: moved.length }) + (failed.length ? ` · ${t('{count} not moved', { count: failed.length })}` : '')))
  if (result.cancelled) card.append(element('p', '', t('Operation stopped. Files already moved stay in the trash; the others remain in the gallery.')))
  if (failed.length) {
    const list = document.createElement('ul')
    for (const item of failed) list.append(element('li', '', `${item.path}: ${t(item.error)}`))
    card.append(list)
  }
  card.append(element('p', 'muted', t('Trashed files can be restored from the Gallery. Nothing is permanently deleted.')))
  $('cleanup-result').replaceChildren(card)
  $('cleanup-result').hidden = false
  updateCleanupSelection()
}
async function completeCleanupTask() {
  const completed = cleanupTask
  cleanupTask = null
  if (completed?.kind === 'trash') {
    if (state.task.result) showCleanupOutcome(state.task.result)
    else {
      showError(new Error(t('The task ended without a summary. Check the log and refresh the suggestions before retrying.')))
      cleanupSelection.clear()
    }
  } else if (completed?.kind === 'analyze') {
    notify(t('Analysis: {status}. Activity lists any files that were not analyzed.', { status: t(state.task.status) }))
  }
  cleanupLoaded = false
  await loadCleanup(cleanupPage, true)
  if (currentView === 'tasks') view('cleanup')
}

document.querySelectorAll('[data-view]').forEach(button => button.addEventListener('click', () => view(button.dataset.view)))
document.querySelectorAll('[data-gallery-view]').forEach(button => button.addEventListener('click', () => galleryTab(button.dataset.galleryView)))
$('dismiss-error').addEventListener('click', clearError)
$('dismiss-notice').addEventListener('click', () => { $('notice-box').hidden = true; $('notice').hidden = true })
enableTabKeyboard('[data-gallery-view]')
enableTabKeyboard('[data-cleanup-mode]')
$('pick-archives').addEventListener('click', () => run(pickArchives, true))
$('discard-previous').addEventListener('click', () => run(discardPrevious, true))
$('choose-root').addEventListener('click', () => run(chooseRoot, true))
$('save-report').addEventListener('click', () => run(saveReport, true))
$('cancel-task').addEventListener('click', () => run(cancelTask))
$('refresh-storage').addEventListener('click', () => run(refreshStorage, true))
$('import').addEventListener('click', () => run(() => task('import'), true))
$('update').addEventListener('click', () => run(() => task('export'), true))
$('empty-gallery').addEventListener('click', () => run(emptyGallery, true))
$('open-gallery').addEventListener('click', () => view('gallery'))
$('open-all').addEventListener('click', () => run(() => openYears(state.library.volumes.map(volume => volume.name.replace(/\.zip$/, ''))), true))
$('scan').addEventListener('click', () => run(() => loadConflicts(1, true), true))
$('previous').addEventListener('click', () => run(() => loadConflicts(page - 1), true))
$('next').addEventListener('click', () => run(() => loadConflicts(page + 1), true))
$('refresh-gallery').addEventListener('click', () => run(() => loadGallery(browsePage, true), true))
for (const id of ['review-filter', 'year-filter', 'month-filter']) $(id).addEventListener('change', () => run(() => loadGallery(1), true))
$('browse-previous').addEventListener('click', () => run(() => loadGallery(browsePage - 1), true))
$('browse-next').addEventListener('click', () => run(() => loadGallery(browsePage + 1), true))
$('refresh-trash').addEventListener('click', () => run(() => loadTrash(trashPage), true))
$('trash-previous').addEventListener('click', () => run(() => loadTrash(trashPage - 1), true))
$('trash-next').addEventListener('click', () => run(() => loadTrash(trashPage + 1), true))
document.querySelectorAll('[data-cleanup-mode]').forEach(button => button.addEventListener('click', () => cleanupTab(button.dataset.cleanupMode)))
$('cleanup-analyze').addEventListener('click', () => run(() => task('analyze'), true))
$('cleanup-refresh').addEventListener('click', () => run(() => loadCleanup(cleanupPage, true), true))
$('cleanup-previous').addEventListener('click', () => run(() => loadCleanup(cleanupPage - 1), true))
$('cleanup-next').addEventListener('click', () => run(() => loadCleanup(cleanupPage + 1), true))
for (const id of ['cleanup-min-size', 'cleanup-when', 'cleanup-precision']) $(id).addEventListener('change', () => run(() => loadCleanup(1), true))
$('cleanup-clear').addEventListener('click', () => run(async () => { cleanupSelection.clear(); syncCleanupChoices(); updateCleanupSelection() }, true))
$('cleanup-trash').addEventListener('click', () => run(cleanupTrash, true))
$('cleanup-show-task').addEventListener('click', () => view('tasks'))
run(initialize, true)
setInterval(async () => {
  if (polling || busy) return
  polling = true
  try { await refresh() } catch (error) { showError(error) } finally { polling = false }
}, 1000)
