const account = document.getElementById('account');
const server = document.getElementById('server');
const form = document.querySelector('form.auth-form');
document.getElementById('next').addEventListener('click', () => {
  for (const input of account.querySelectorAll('input')) if (!input.reportValidity()) return;
  account.hidden = true;
  server.hidden = false;
  server.querySelector('input').focus();
});
account.addEventListener('keydown', event => {
  if (event.key !== 'Enter' || event.target.tagName !== 'INPUT') return;
  event.preventDefault();
  document.getElementById('next').click();
});
document.getElementById('back').addEventListener('click', () => {
  server.hidden = true;
  account.hidden = false;
  account.querySelector('input').focus();
});
form.addEventListener('submit', event => {
  if (account.hidden) return;
  event.preventDefault();
  document.getElementById('next').click();
});
