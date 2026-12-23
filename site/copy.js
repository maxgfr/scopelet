// A Copy button on the install commands, without their "$" prompts. Nothing is sent or stored;
// without JavaScript, or without a clipboard (plain http), the page is the same, buttons aside.
if (navigator.clipboard) {
  for (const block of document.querySelectorAll('#install .term')) {
    const button = document.createElement('button');
    button.type = 'button';
    button.className = 'copy';
    button.textContent = 'Copy';
    button.setAttribute('aria-label', `Copy the commands: ${block.previousElementSibling.textContent}`);

    const status = document.createElement('span');
    status.className = 'copied';
    status.setAttribute('role', 'status');

    button.addEventListener('click', async () => {
      const commands = block.cloneNode(true);
      for (const prompt of commands.querySelectorAll('.p')) prompt.remove();
      try {
        await navigator.clipboard.writeText(commands.textContent.replace(/^ /gm, '').trim());
        status.textContent = 'Copied';
      } catch {
        status.textContent = 'Copy refused by the browser: select the text instead';
      }
      setTimeout(() => { status.textContent = ''; }, 3000);
    });

    const row = document.createElement('div');
    row.className = 'copy-row';
    row.append(button, status);
    block.after(row);
  }
}
