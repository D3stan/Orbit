import assert from 'node:assert/strict';
import { checkRescanRequests } from './rescan.mjs';

// Start and finish on the indexed preview drive with both side panels visible.
export async function checkInteractions(page) {
  const drive = 'Studio SSD (O:)';
  const projects = 'Studio Projects';
  const locations = page.getByRole('navigation', { name: 'Drives and folders' });
  const path = page.getByRole('navigation', { name: 'Folder path' });
  const crumb = name => path.getByRole('button', { name, exact: true });
  const list = page.getByRole('listbox', { name: 'Files and folders' });
  const search = page.getByRole('searchbox', { name: 'Search indexed names' });
  const scope = page.getByRole('combobox', { name: 'Search scope' });
  const filters = page.getByRole('combobox', { name: 'Filters' });
  const inspector = page.getByRole('complementary', { name: 'Inspector' });
  const review = page.getByRole('dialog', { name: 'Review list' });
  const reviewButton = page.getByRole('button', { name: /^Review list/ });
  const sunburst = page.getByRole('application', { name: /^Disk sunburst:/ });

  async function checkFolder(name, selection) {
    await page.getByRole('heading', { level: 1, name, exact: true }).waitFor();
    assert.equal(await crumb(name).getAttribute('aria-current'), 'true', `Current folder: ${name}`);
    await list.getByRole('option', { selected: true }).getByText(selection, { exact: true }).waitFor();
    await inspector.getByRole('heading', { name: selection, exact: true }).waitFor();
  }

  await checkFolder(drive, projects);
  await sunburst.waitFor();
  await page.getByRole('button', { name: 'Treemap', exact: true }).click();
  await page.getByRole('application', { name: /^Disk treemap:/ }).waitFor();
  await page.getByRole('button', { name: 'Sunburst', exact: true }).click();
  await sunburst.waitFor();

  // Tab from the last breadcrumb into the map and open the selected folder.
  await crumb(drive).focus();
  await page.keyboard.press('Tab');
  await sunburst.and(page.locator(':focus')).waitFor();
  await page.keyboard.press('Enter');
  await checkFolder(projects, 'North Coast');
  await list.getByRole('option', { name: /^North Coast/ }).dblclick();
  await checkFolder('North Coast', 'Footage');
  await page.keyboard.press('Alt+ArrowLeft');
  await checkFolder(projects, 'North Coast');
  await page.keyboard.press('Alt+ArrowRight');
  await checkFolder('North Coast', 'Footage');

  // North Coast has one direct child of each kind. Selection should follow the filter.
  await filters.selectOption({ label: 'Files' });
  await checkFolder('North Coast', 'Final cut.mp4');
  assert.equal(await list.getByRole('option').count(), 1);
  await filters.selectOption({ label: 'Folders' });
  await checkFolder('North Coast', 'Footage');
  assert.equal(await list.getByRole('option').count(), 1);
  await crumb(drive).click();
  await checkFolder(drive, projects);
  assert.equal(await filters.inputValue(), 'All items');

  // Both movies are nested below the root. Wait for the debounced results in each scope.
  await page.keyboard.press('Control+f');
  await search.and(page.locator(':focus')).waitFor();
  await search.fill('.mov');
  await list.getByRole('status').filter({ hasText: 'No matches' }).waitFor();
  await scope.selectOption({ label: 'Entire scan' });
  await checkFolder(drive, 'Sunset.mov');
  await page.keyboard.press('ArrowDown');
  await list.and(page.locator(':focus')).waitFor();
  await page.keyboard.press('ArrowDown');
  await checkFolder(drive, 'Inlet.mov');
  await inspector.getByRole('button', { name: 'Add to review list' }).click();
  await reviewButton.getByText('1 saved this session').waitFor();
  await page.keyboard.press('Escape');
  await checkFolder(drive, projects);
  assert.equal(await search.inputValue(), '');
  assert.equal(await scope.inputValue(), 'here');

  // Opening a saved file navigates to its real parent and restores that file's selection.
  await reviewButton.click();
  await review.getByTitle('O:\\Studio Projects\\North Coast\\Footage\\Inlet.mov', { exact: true }).click();
  await review.waitFor({ state: 'hidden' });
  await checkFolder('Footage', 'Inlet.mov');
  await reviewButton.click();
  await review.getByTitle('Remove from review list').click();
  await review.getByRole('heading', { name: 'No saved items' }).waitFor();
  await page.keyboard.press('Escape');
  await review.waitFor({ state: 'hidden' });
  await inspector.getByRole('button', { name: 'Add to review list' }).waitFor();
  await crumb(drive).click();
  await checkFolder(drive, projects);

  // Visiting an unindexed location must leave the saved scan available.
  await locations.getByRole('button', { name: /^Documents/ }).click();
  await page.getByRole('heading', { level: 1, name: 'Documents' }).waitFor();
  await page.getByRole('heading', { name: 'Ready to scan', exact: true }).waitFor();
  assert.equal(await list.count(), 0);
  await locations.getByRole('button', { name: /Studio SSD/ }).click();
  await checkFolder(drive, projects);
  await sunburst.waitFor();
  assert.equal(await page.getByRole('dialog').count(), 0);
  assert.equal(await page.getByRole('alert').count(), 0);
  await checkRescanRequests(page);
}
