// mdBook's menu bar in our words: the title leads back to the site, and of its themes only the
// two that docs.css restyles are offered.
{
  const title = document.querySelector('.menu-title');
  const home = document.createElement('a');
  home.href = path_to_root + '../';
  home.textContent = 'Dizzy Spell';
  title.replaceChildren(home);

  for (const name of ['rust', 'coal', 'ayu']) {
    document.getElementById(`mdbook-theme-${name}`)?.closest('li').remove();
  }
  const dark = document.getElementById('mdbook-theme-navy');
  if (dark) dark.textContent = 'Dark';

  const search = document.getElementById('mdbook-searchbar');
  if (search) search.placeholder = 'Search the docs';
}
