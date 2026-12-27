const $ = s => document.querySelector(s);
async function draw() {
  const people = await (await fetch('/api/people')).json();
  $('#people').replaceChildren(...people.map(p => Object.assign(document.createElement('li'), { textContent: p })));
}
$('#add').addEventListener('submit', async e => {
  e.preventDefault();
  const name = $('#name').value;
  $('#toast').hidden = true;
  await fetch('/api/people', { method: 'POST', body: name });
  await draw();
  const fresh = $('#toast').cloneNode();
  fresh.textContent = `Saved ${name}`;
  fresh.hidden = false;
  $('#toast').replaceWith(fresh);
});
draw();
new EventSource('/events').onmessage = () => location.reload();
