# Changelog

## 1.2.0

- Compares the two open folders and transfers only what is new or has changed. Never deletes anything
- Drag files into another folder on the same side, or onto the path above the list, to move them there. With a way back
- Sorts by name, date or size
- The time a file was last changed is kept when it is transferred, if the server allows it
- Deleting goes on reliably after the connection was lost in the middle of it

## 1.1.4

- Select several files with Ctrl and Shift, or everything at once with the box below the list
- The right mouse button opens a menu where the mouse is. It works for everything that is selected, and on the empty part of a list
- Deleting shows in the blue bar instead of a dialog, and you can go on working meanwhile
- Questions about files that exist have a visible button to cancel
- Security: limits for servers that send endless listings, and an update of the library that talks to the keyring

## 1.1.3

- A button next to the search shows the newest state of the folder on the server

## 1.1.2

- Deletes folders with many files much faster, and shows how many are gone

## 1.1.1

- Transfers up to four files at the same time. If a server allows fewer connections, the app makes do with those
- Many small files over SFTP: servers that can unpack an archive get them all together, if you want
- “Check for updates” under “About My FTP”. It only asks GitHub for the newest version when you choose it

## 1.0.0

First release.

- SFTP, FTPS and FTP. Finds the encrypted connection by itself
- Your PC on the left, the server on the right: drag files across, or in from the file manager
- Resumes interrupted transfers, and never leaves half a file in the place of an old one
- Opens files in your own editor and uploads every save
- Renames, deletes, creates folders and changes permissions
- Passwords in the keyring of the desktop, sign-in with key files
- English, German, Spanish, French, Italian and Portuguese (Brazil)
- Packages for Debian, Ubuntu, Fedora and openSUSE
