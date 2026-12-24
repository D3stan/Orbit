import assert from 'node:assert/strict';

// Start and finish on the indexed preview drive with both side panels visible.
export async function checkInteractions(page) {
  const drive = 'Studio SSD (O:)';
  const projects = 'Studio Projects';
  const locations = page.getByRole('navigation', { name: 'Drives and folders' });
  const path = page.getByRole('navigation', { name: 'Folder path' });
  const crumb = name => path.getByRole('button', { name, exact: true });
  const list = page.getByRole('listbox', { name: 'Files and folders' });
  const inspector = page.getByRole('complementary', { name: 'Inspector' });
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
}
